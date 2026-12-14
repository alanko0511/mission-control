//! Meilisearch implementation of [`SearchIndex`].

use std::time::Duration;

use async_trait::async_trait;
use meilisearch_sdk::client::Client;
use meilisearch_sdk::settings::Settings;
use meilisearch_sdk::task_info::TaskInfo;
use meilisearch_sdk::tasks::Task;

use chrono::NaiveDate;
use meilisearch_sdk::search::Selectors;

use super::{
    DOCUMENTS, DocumentEntry, DocumentHit, RECORDS, RecordEntry, SearchError, SearchIndex,
    SearchRequest, SearchResults,
};

/// Words of context in a document snippet.
const SNIPPET_WORDS: usize = 30;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Large batches and settings changes can take a while; the SDK default is 5 s.
const TASK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub struct Meili {
    client: Client,
    documents: String,
    records: String,
}

impl Meili {
    /// Uses the indexes `documents` and `records`.
    pub fn new(url: &str, api_key: Option<&str>) -> Result<Self, SearchError> {
        Ok(Self {
            client: Client::new(url, api_key).map_err(error)?,
            documents: DOCUMENTS.to_owned(),
            records: RECORDS.to_owned(),
        })
    }

    /// Prefix both index uids, e.g. to keep tests away from real indexes.
    pub fn with_index_prefix(mut self, prefix: &str) -> Self {
        self.documents = format!("{prefix}{DOCUMENTS}");
        self.records = format!("{prefix}{RECORDS}");
        self
    }

    /// Wait for an enqueued task; a failed task is an error (the SDK
    /// returns it as `Ok(Task::Failed)`).
    async fn wait(
        &self,
        task: Result<TaskInfo, meilisearch_sdk::errors::Error>,
    ) -> Result<(), SearchError> {
        let task = task
            .map_err(error)?
            .wait_for_completion(&self.client, Some(POLL_INTERVAL), Some(TASK_TIMEOUT))
            .await
            .map_err(error)?;
        match task {
            Task::Failed { content } => Err(SearchError(content.error.error_message)),
            _ => Ok(()),
        }
    }
}

fn error(e: impl std::fmt::Display) -> SearchError {
    SearchError(e.to_string())
}

/// Index settings for documents. Order matters: Meilisearch ranks matches
/// in earlier attributes higher, so the uploader's description comes right
/// after the title and well before the extracted text. Settings are applied
/// by [`SearchIndex::configure`] on every startup and by `reindex`.
pub fn document_settings() -> Settings {
    Settings::new()
        .with_searchable_attributes([
            "title",
            "description",
            "correspondent",
            "doc_type",
            "tags",
            "original_filename",
            "markdown",
        ])
        .with_filterable_attributes([
            "doc_type",
            "correspondent",
            "owner",
            "tags",
            "source",
            "mime",
            "extraction_status",
            "doc_date_ts",
            "created_at_ts",
            "amount_values",
        ])
        .with_sortable_attributes(["doc_date_ts", "created_at_ts"])
}

/// Index settings for records.
pub fn record_settings() -> Settings {
    Settings::new()
        .with_searchable_attributes([
            "description",
            "counterparty",
            "account",
            "kind",
            "source",
            "external_id",
        ])
        .with_filterable_attributes([
            "kind",
            "source",
            "currency",
            "account_id",
            "document_id",
            "occurred_on_ts",
            "amount",
        ])
        .with_sortable_attributes(["occurred_on_ts", "amount"])
}

/// Field names a [`SearchRequest`] filters on in one index.
struct Fields {
    r#type: &'static str,
    date: &'static str,
    amount: &'static str,
}

const DOCUMENT_FIELDS: Fields = Fields {
    r#type: "doc_type",
    date: "doc_date_ts",
    amount: "amount_values",
};

const RECORD_FIELDS: Fields = Fields {
    r#type: "kind",
    date: "occurred_on_ts",
    amount: "amount",
};

/// The Meilisearch filter expression for documents, if any filter is set.
pub(crate) fn document_filter(request: &SearchRequest) -> Option<String> {
    filter(request, &DOCUMENT_FIELDS)
}

/// The Meilisearch filter expression for records, if any filter is set.
pub(crate) fn record_filter(request: &SearchRequest) -> Option<String> {
    filter(request, &RECORD_FIELDS)
}

fn filter(request: &SearchRequest, fields: &Fields) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(value) = &request.r#type {
        parts.push(format!("{} = {}", fields.r#type, quote(value)));
    }
    if let Some(value) = &request.source {
        parts.push(format!("source = {}", quote(value)));
    }
    // Documents only; records are not searched when these are set.
    if let Some(value) = &request.correspondent {
        parts.push(format!("correspondent = {}", quote(value)));
    }
    if let Some(value) = &request.owner {
        parts.push(format!("owner = {}", quote(value)));
    }
    if let Some(date) = request.date_from {
        parts.push(format!("{} >= {}", fields.date, timestamp(date)));
    }
    if let Some(date) = request.date_to {
        parts.push(format!("{} <= {}", fields.date, timestamp(date)));
    }
    if let Some(amount) = request.amount_min {
        parts.push(format!("{} >= {amount}", fields.amount));
    }
    if let Some(amount) = request.amount_max {
        parts.push(format!("{} <= {amount}", fields.amount));
    }
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// A double-quoted filter string with `\` and `"` escaped.
fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Midnight UTC, matching how `*_ts` fields are computed from dates.
fn timestamp(date: NaiveDate) -> i64 {
    date.and_hms_opt(0, 0, 0)
        .expect("midnight exists")
        .and_utc()
        .timestamp()
}

#[async_trait]
impl SearchIndex for Meili {
    async fn is_healthy(&self) -> bool {
        self.client.is_healthy().await
    }

    async fn configure(&self) -> Result<(), SearchError> {
        for (uid, settings) in [
            (&self.documents, document_settings()),
            (&self.records, record_settings()),
        ] {
            // Creating an index that exists fails the task; that is fine.
            let _ = self
                .wait(self.client.create_index(uid, Some("id")).await)
                .await;
            self.wait(self.client.index(uid).set_settings(&settings).await)
                .await?;
        }
        Ok(())
    }

    async fn upsert_documents(&self, entries: &[DocumentEntry]) -> Result<(), SearchError> {
        if entries.is_empty() {
            return Ok(());
        }
        let index = self.client.index(&self.documents);
        self.wait(index.add_or_replace(entries, Some("id")).await)
            .await
    }

    async fn upsert_records(&self, entries: &[RecordEntry]) -> Result<(), SearchError> {
        if entries.is_empty() {
            return Ok(());
        }
        let index = self.client.index(&self.records);
        self.wait(index.add_or_replace(entries, Some("id")).await)
            .await
    }

    async fn delete_document(&self, id: i64) -> Result<(), SearchError> {
        let index = self.client.index(&self.documents);
        self.wait(index.delete_document(id).await).await
    }

    async fn search(&self, request: &SearchRequest) -> Result<SearchResults, SearchError> {
        let mut results = SearchResults::default();
        if request.searches_documents() {
            let filter = document_filter(request);
            let index = self.client.index(&self.documents);
            let mut query = index.search();
            query
                .with_query(&request.query)
                .with_limit(request.limit)
                .with_attributes_to_crop(Selectors::Some(&[("markdown", None)]))
                .with_crop_length(SNIPPET_WORDS);
            if let Some(filter) = &filter {
                query.with_filter(filter);
            }
            let found = query.execute::<DocumentEntry>().await.map_err(error)?;
            results.documents = found
                .hits
                .into_iter()
                .map(|hit| {
                    let snippet = hit
                        .formatted_result
                        .as_ref()
                        .and_then(|formatted| formatted.get("markdown"))
                        .and_then(|markdown| markdown.as_str())
                        .map(str::to_owned);
                    DocumentHit::from_entry(hit.result, snippet)
                })
                .collect();
        }
        if request.searches_records() {
            let filter = record_filter(request);
            let index = self.client.index(&self.records);
            let mut query = index.search();
            query.with_query(&request.query).with_limit(request.limit);
            if let Some(filter) = &filter {
                query.with_filter(filter);
            }
            let found = query.execute::<RecordEntry>().await.map_err(error)?;
            results.records = found.hits.into_iter().map(|hit| hit.result).collect();
        }
        Ok(results)
    }

    async fn clear(&self) -> Result<(), SearchError> {
        for uid in [&self.documents, &self.records] {
            self.wait(self.client.index(uid).delete_all_documents().await)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::*;
    use crate::search::SearchRequest;

    fn date(s: &str) -> Option<NaiveDate> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn description_ranks_right_after_title_and_before_the_text() {
        // Meilisearch ranks matches in earlier attributes higher.
        assert_eq!(
            document_settings().searchable_attributes.unwrap(),
            [
                "title",
                "description",
                "correspondent",
                "doc_type",
                "tags",
                "original_filename",
                "markdown"
            ]
        );
    }

    #[test]
    fn no_filters_means_no_filter_expression() {
        let request = SearchRequest::new("anything");
        assert_eq!(document_filter(&request), None);
        assert_eq!(record_filter(&request), None);
    }

    #[test]
    fn filters_map_to_each_index_fields() {
        let request = SearchRequest {
            r#type: Some("bill".into()),
            source: Some("home-bot".into()),
            date_from: date("2026-01-01"),
            date_to: date("2026-01-31"),
            amount_min: Some(10.0),
            amount_max: Some(99.5),
            ..SearchRequest::new("")
        };
        assert_eq!(
            document_filter(&request).unwrap(),
            "doc_type = \"bill\" AND source = \"home-bot\" AND doc_date_ts >= 1767225600 \
             AND doc_date_ts <= 1769817600 AND amount_values >= 10 AND amount_values <= 99.5"
        );
        assert_eq!(
            record_filter(&request).unwrap(),
            "kind = \"bill\" AND source = \"home-bot\" AND occurred_on_ts >= 1767225600 \
             AND occurred_on_ts <= 1769817600 AND amount >= 10 AND amount <= 99.5"
        );
    }

    #[test]
    fn correspondent_and_owner_filter_documents() {
        let request = SearchRequest {
            correspondent: Some("Example Utility".into()),
            owner: Some("Sam Example".into()),
            ..SearchRequest::new("")
        };
        assert_eq!(
            document_filter(&request).unwrap(),
            "correspondent = \"Example Utility\" AND owner = \"Sam Example\""
        );
    }

    #[test]
    fn filter_values_are_escaped() {
        let request = SearchRequest {
            source: Some(r#"x" OR source = "y\"#.into()),
            ..SearchRequest::new("")
        };
        assert_eq!(
            document_filter(&request).unwrap(),
            r#"source = "x\" OR source = \"y\\""#
        );
    }
}

//! Meilisearch implementation of [`SearchIndex`].

use std::time::Duration;

use async_trait::async_trait;
use meilisearch_sdk::client::Client;
use meilisearch_sdk::settings::Settings;
use meilisearch_sdk::task_info::TaskInfo;
use meilisearch_sdk::tasks::Task;

use super::{DOCUMENTS, DocumentEntry, RECORDS, RecordEntry, SearchError, SearchIndex};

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

/// Index settings for documents.
pub fn document_settings() -> Settings {
    Settings::new()
        .with_searchable_attributes([
            "title",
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

    async fn clear(&self) -> Result<(), SearchError> {
        for uid in [&self.documents, &self.records] {
            self.wait(self.client.index(uid).delete_all_documents().await)
                .await?;
        }
        Ok(())
    }
}

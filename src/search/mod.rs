//! Search index: a derived copy of documents and records, rebuilt from
//! Postgres at any time with `mission-control reindex`.
//!
//! [`SearchIndex`] is the seam: [`Meili`] talks to Meilisearch,
//! [`MemoryIndex`] keeps entries in memory (tests, or running without a
//! search server).

mod meili;
mod memory;

use async_trait::async_trait;
use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

pub use meili::Meili;
pub use memory::MemoryIndex;

/// Index uids.
pub const DOCUMENTS: &str = "documents";
pub const RECORDS: &str = "records";

/// Rows sent to the index per batch during a reindex.
const BATCH: i64 = 500;

#[derive(Debug, Clone, thiserror::Error)]
#[error("search index: {0}")]
pub struct SearchError(pub String);

#[async_trait]
pub trait SearchIndex: Send + Sync {
    async fn is_healthy(&self) -> bool;
    /// Create the indexes and apply their settings (idempotent).
    async fn configure(&self) -> Result<(), SearchError>;
    async fn upsert_documents(&self, entries: &[DocumentEntry]) -> Result<(), SearchError>;
    async fn upsert_records(&self, entries: &[RecordEntry]) -> Result<(), SearchError>;
    /// Remove one document's entry; a missing entry is not an error.
    async fn delete_document(&self, id: i64) -> Result<(), SearchError>;
    /// Remove every entry from both indexes (settings are kept).
    async fn clear(&self) -> Result<(), SearchError>;
    /// Full-text search with filters across documents and/or records.
    async fn search(&self, request: &SearchRequest) -> Result<SearchResults, SearchError>;
}

/// Which indexes a search covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    #[default]
    All,
    Documents,
    Records,
}

impl Target {
    pub fn documents(self) -> bool {
        matches!(self, Target::All | Target::Documents)
    }

    pub fn records(self) -> bool {
        matches!(self, Target::All | Target::Records)
    }
}

/// A search. Filters are ANDed; `type` is the document type or record kind,
/// dates are the document date or record date, amounts match any amount
/// on a document or the record amount. `correspondent` and `owner` only
/// exist on documents: setting either leaves records out.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchRequest {
    pub query: String,
    pub target: Target,
    pub r#type: Option<String>,
    pub source: Option<String>,
    pub correspondent: Option<String>,
    pub owner: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    pub amount_min: Option<f64>,
    pub amount_max: Option<f64>,
    /// Maximum hits per index.
    pub limit: usize,
}

impl SearchRequest {
    pub const DEFAULT_LIMIT: usize = 20;

    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            target: Target::All,
            r#type: None,
            source: None,
            correspondent: None,
            owner: None,
            date_from: None,
            date_to: None,
            amount_min: None,
            amount_max: None,
            limit: Self::DEFAULT_LIMIT,
        }
    }

    pub fn searches_documents(&self) -> bool {
        self.target.documents()
    }

    pub fn searches_records(&self) -> bool {
        self.target.records() && self.correspondent.is_none() && self.owner.is_none()
    }
}

/// A matching document, without its full text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, sqlx::FromRow)]
pub struct DocumentHit {
    pub id: i64,
    pub title: Option<String>,
    /// The uploader's short summary; `null` if the document has none.
    pub description: Option<String>,
    pub original_filename: String,
    pub correspondent: Option<String>,
    pub doc_type: Option<String>,
    pub doc_date: Option<String>,
    pub owner: Option<String>,
    pub tags: Vec<String>,
    pub source: Option<String>,
    /// A short excerpt of the text around the match, if any.
    pub snippet: Option<String>,
}

impl DocumentHit {
    pub fn from_entry(entry: DocumentEntry, snippet: Option<String>) -> Self {
        Self {
            id: entry.id,
            title: entry.title,
            description: entry.description,
            original_filename: entry.original_filename,
            correspondent: entry.correspondent,
            doc_type: entry.doc_type,
            doc_date: entry.doc_date,
            owner: entry.owner,
            tags: entry.tags,
            source: entry.source,
            snippet,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, JsonSchema)]
pub struct SearchResults {
    pub documents: Vec<DocumentHit>,
    pub records: Vec<RecordEntry>,
}

/// A document as indexed. Dates are `YYYY-MM-DD` strings for display plus
/// `*_ts` Unix timestamps, because Meilisearch range filters and sorting
/// only work on numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct DocumentEntry {
    pub id: i64,
    pub title: Option<String>,
    pub description: Option<String>,
    pub original_filename: String,
    pub mime: String,
    pub correspondent: Option<String>,
    pub doc_type: Option<String>,
    pub doc_date: Option<String>,
    pub doc_date_ts: Option<i64>,
    pub owner: Option<String>,
    pub tags: Vec<String>,
    pub amounts: serde_json::Value,
    /// The numeric values of `amounts`, for range filters.
    pub amount_values: Vec<f64>,
    pub source: Option<String>,
    pub extraction_status: String,
    pub markdown: Option<String>,
    pub created_at_ts: i64,
}

/// A record as indexed. `amount` is a float here (filtering and sorting
/// only); Postgres keeps the exact decimal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, sqlx::FromRow)]
pub struct RecordEntry {
    pub id: i64,
    pub kind: String,
    pub source: String,
    pub external_id: String,
    pub occurred_on: String,
    pub occurred_on_ts: i64,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    pub amount: Option<f64>,
    pub currency: Option<String>,
    pub account_id: Option<i64>,
    pub account: Option<String>,
    pub document_id: Option<i64>,
    pub counterparty: Option<String>,
    pub description: Option<String>,
    pub data: serde_json::Value,
}

const DOCUMENT_SELECT: &str = "
    SELECT d.id, d.title, d.description, d.original_filename, d.mime, d.correspondent,
           d.doc_type,
           to_char(d.doc_date, 'YYYY-MM-DD') AS doc_date,
           extract(epoch FROM d.doc_date)::bigint AS doc_date_ts,
           p.name AS owner, d.tags, d.amounts,
           ARRAY(SELECT (a->>'amount')::float8 FROM jsonb_array_elements(d.amounts) a)
               AS amount_values,
           d.source, d.extraction_status, d.markdown,
           extract(epoch FROM d.created_at)::bigint AS created_at_ts
    FROM documents d LEFT JOIN people p ON p.id = d.owner_id";

pub(crate) const RECORD_SELECT: &str = "
    SELECT r.id, r.kind, r.source, r.external_id,
           to_char(r.occurred_on, 'YYYY-MM-DD') AS occurred_on,
           extract(epoch FROM r.occurred_on)::bigint AS occurred_on_ts,
           to_char(r.period_start, 'YYYY-MM-DD') AS period_start,
           to_char(r.period_end, 'YYYY-MM-DD') AS period_end,
           r.amount::float8 AS amount, r.currency, r.account_id,
           a.institution || ' / ' || a.name AS account,
           r.document_id, r.counterparty, r.description, r.data
    FROM records r LEFT JOIN accounts a ON a.id = r.account_id";

/// Load one document from Postgres and (re)index it.
pub async fn index_document(
    pool: &PgPool,
    index: &dyn SearchIndex,
    id: i64,
) -> Result<(), ReindexError> {
    let entry: DocumentEntry = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{DOCUMENT_SELECT} WHERE d.id = $1"
    )))
    .bind(id)
    .fetch_one(pool)
    .await?;
    index.upsert_documents(&[entry]).await?;
    Ok(())
}

/// Load records from Postgres and (re)index them.
pub async fn index_records(
    pool: &PgPool,
    index: &dyn SearchIndex,
    ids: &[i64],
) -> Result<(), ReindexError> {
    if ids.is_empty() {
        return Ok(());
    }
    let entries: Vec<RecordEntry> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{RECORD_SELECT} WHERE r.id = ANY($1) ORDER BY r.id"
    )))
    .bind(ids)
    .fetch_all(pool)
    .await?;
    index.upsert_records(&entries).await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum ReindexError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Search(#[from] SearchError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReindexStats {
    pub documents: usize,
    pub records: usize,
}

/// Rebuild both indexes from Postgres: apply settings, clear, then send all
/// rows in id order, in batches.
pub async fn reindex(pool: &PgPool, index: &dyn SearchIndex) -> Result<ReindexStats, ReindexError> {
    index.configure().await?;
    index.clear().await?;

    let mut stats = ReindexStats {
        documents: 0,
        records: 0,
    };
    let mut after = 0_i64;
    loop {
        let batch: Vec<DocumentEntry> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{DOCUMENT_SELECT} WHERE d.id > $1 ORDER BY d.id LIMIT $2"
        )))
        .bind(after)
        .bind(BATCH)
        .fetch_all(pool)
        .await?;
        let Some(last) = batch.last() else { break };
        after = last.id;
        index.upsert_documents(&batch).await?;
        stats.documents += batch.len();
    }
    let mut after = 0_i64;
    loop {
        let batch: Vec<RecordEntry> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "{RECORD_SELECT} WHERE r.id > $1 ORDER BY r.id LIMIT $2"
        )))
        .bind(after)
        .bind(BATCH)
        .fetch_all(pool)
        .await?;
        let Some(last) = batch.last() else { break };
        after = last.id;
        index.upsert_records(&batch).await?;
        stats.records += batch.len();
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_only_filters_leave_records_out() {
        let all = SearchRequest::new("x");
        assert!(all.searches_documents() && all.searches_records());
        for request in [
            SearchRequest {
                correspondent: Some("Example Utility".into()),
                ..all.clone()
            },
            SearchRequest {
                owner: Some("Sam Example".into()),
                ..all.clone()
            },
        ] {
            assert!(request.searches_documents());
            assert!(!request.searches_records());
        }
        let records = SearchRequest {
            target: Target::Records,
            ..all
        };
        assert!(!records.searches_documents() && records.searches_records());
    }
}

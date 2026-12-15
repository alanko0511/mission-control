//! Reading documents back out of Postgres, and editing their description.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::description::Description;
use crate::listing::{ListError, Page, check_range, contains_pattern, text};
use crate::search::{self, DocumentHit, SearchIndex};

/// A document with its metadata and extracted text.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Document {
    pub id: i64,
    pub sha256: String,
    #[serde(skip)]
    pub file_ref: String,
    pub mime: String,
    pub original_filename: String,
    pub size_bytes: i64,
    pub title: Option<String>,
    /// Short plain-text summary from the uploader; `null` for documents
    /// stored before descriptions existed (or dropped into the inbox).
    pub description: Option<String>,
    pub correspondent: Option<String>,
    pub doc_type: Option<String>,
    pub doc_date: Option<NaiveDate>,
    pub owner: Option<String>,
    pub amounts: serde_json::Value,
    pub tags: Vec<String>,
    pub markdown: Option<String>,
    pub extraction_method: String,
    pub extraction_status: String,
    pub extraction_error: Option<String>,
    pub source: Option<String>,
    pub extra: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub async fn get(pool: &PgPool, id: i64) -> Result<Option<Document>, sqlx::Error> {
    sqlx::query_as(
        "SELECT d.id, d.sha256, d.file_ref, d.mime, d.original_filename, d.size_bytes, d.title,
                d.description, d.correspondent, d.doc_type, d.doc_date, p.name AS owner,
                d.amounts, d.tags, d.markdown, d.extraction_method, d.extraction_status, d.extraction_error,
                d.source, d.extra, d.created_at, d.updated_at
         FROM documents d LEFT JOIN people p ON p.id = d.owner_id
         WHERE d.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Filters for [`list`]; `None` matches everything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListFilter {
    pub doc_type: Option<String>,
    /// Text the correspondent contains, case-insensitive.
    pub correspondent: Option<String>,
    /// Person name.
    pub owner: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
    /// Who supplied it (bot name, "ui", "inbox").
    pub source: Option<String>,
    /// Tags the document must all have (exact).
    pub tags: Vec<String>,
}

/// Order of a document list; ties are broken by id in the same direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentSort {
    /// Newest document date first, undated last (default).
    #[default]
    DocDateDesc,
    /// Oldest document date first, undated last.
    DocDateAsc,
    /// Newest upload first.
    CreatedDesc,
    CreatedAsc,
}

impl DocumentSort {
    fn order_by(self) -> &'static str {
        match self {
            DocumentSort::DocDateDesc => "d.doc_date DESC NULLS LAST, d.id DESC",
            DocumentSort::DocDateAsc => "d.doc_date ASC NULLS LAST, d.id ASC",
            DocumentSort::CreatedDesc => "d.created_at DESC, d.id DESC",
            DocumentSort::CreatedAsc => "d.created_at ASC, d.id ASC",
        }
    }
}

/// Query parameters of `GET /api/v1/documents`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// Document type, exact (e.g. "bill").
    #[serde(default)]
    pub doc_type: Option<String>,
    /// Text the correspondent contains, case-insensitive ("telecom"
    /// matches "Example Telecom Canada"); `%` and `_` are literal.
    #[serde(default)]
    pub correspondent: Option<String>,
    /// The owning person's name, exact.
    #[serde(default)]
    pub owner: Option<String>,
    /// Comma-separated tags; a document must have all of them.
    #[serde(default)]
    pub tags: Option<String>,
    /// Who supplied it (bot name, "ui", "inbox"), exact.
    #[serde(default)]
    pub source: Option<String>,
    /// Earliest document date, YYYY-MM-DD (inclusive; undated documents
    /// never match a date filter).
    #[serde(default)]
    pub from: Option<NaiveDate>,
    /// Latest document date, YYYY-MM-DD (inclusive).
    #[serde(default)]
    pub to: Option<NaiveDate>,
    #[serde(default)]
    pub sort: DocumentSort,
    /// 1 to [`crate::listing::MAX_LIMIT`] (default 50).
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

impl ListParams {
    /// The validated filter, sort and page.
    pub fn parse(self) -> Result<(ListFilter, DocumentSort, Page), ListError> {
        let page = Page::new(self.limit, self.offset)?;
        check_range(self.from, self.to)?;
        let tags = self
            .tags
            .iter()
            .flat_map(|tags| tags.split(','))
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect();
        let filter = ListFilter {
            doc_type: text(self.doc_type),
            correspondent: text(self.correspondent),
            owner: text(self.owner),
            date_from: self.from,
            date_to: self.to,
            source: text(self.source),
            tags,
        };
        Ok((filter, self.sort, page))
    }
}

/// A document as listed: metadata without its text.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct DocumentSummary {
    pub id: i64,
    pub title: Option<String>,
    pub description: Option<String>,
    pub original_filename: String,
    pub mime: String,
    pub size_bytes: i64,
    pub doc_type: Option<String>,
    pub doc_date: Option<NaiveDate>,
    pub correspondent: Option<String>,
    pub owner: Option<String>,
    pub tags: Vec<String>,
    pub source: Option<String>,
    pub extraction_status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<DocumentSummary> for DocumentHit {
    fn from(d: DocumentSummary) -> Self {
        Self {
            id: d.id,
            title: d.title,
            description: d.description,
            original_filename: d.original_filename,
            correspondent: d.correspondent,
            doc_type: d.doc_type,
            doc_date: d.doc_date.map(|date| date.format("%Y-%m-%d").to_string()),
            owner: d.owner,
            tags: d.tags,
            source: d.source,
            snippet: None,
        }
    }
}

/// Documents matching `filter`, newest document date first (undated
/// last), then newest upload.
pub async fn list(
    pool: &PgPool,
    filter: &ListFilter,
    limit: i64,
    offset: i64,
) -> Result<Vec<DocumentSummary>, sqlx::Error> {
    list_sorted(pool, filter, DocumentSort::default(), limit, offset).await
}

/// Documents matching `filter`, in `sort` order.
pub async fn list_sorted(
    pool: &PgPool,
    filter: &ListFilter,
    sort: DocumentSort,
    limit: i64,
    offset: i64,
) -> Result<Vec<DocumentSummary>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT d.id, d.title, d.description, d.original_filename, d.mime, d.size_bytes,
                d.doc_type, d.doc_date, d.correspondent, p.name AS owner, d.tags, d.source,
                d.extraction_status, d.created_at, d.updated_at
         FROM documents d LEFT JOIN people p ON p.id = d.owner_id
         WHERE ($1::text IS NULL OR d.doc_type = $1)
           AND ($2::text IS NULL OR d.correspondent ILIKE $2 ESCAPE '\\')
           AND ($3::text IS NULL OR p.name = $3)
           AND ($4::date IS NULL OR d.doc_date >= $4)
           AND ($5::date IS NULL OR d.doc_date <= $5)
           AND ($6::text IS NULL OR d.source = $6)
           AND d.tags @> $7::text[]
         ORDER BY {}
         LIMIT $8 OFFSET $9",
        sort.order_by()
    )))
    .bind(&filter.doc_type)
    .bind(filter.correspondent.as_deref().map(contains_pattern))
    .bind(&filter.owner)
    .bind(filter.date_from)
    .bind(filter.date_to)
    .bind(&filter.source)
    .bind(&filter.tags)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

/// Replace a document's description and re-index it. Returns `false` if
/// there is no document `id`. An index failure is only logged: Postgres
/// has the new value and `reindex` repairs the index.
pub async fn set_description(
    pool: &PgPool,
    index: &dyn SearchIndex,
    id: i64,
    description: &Description,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query("UPDATE documents SET description = $2 WHERE id = $1")
        .bind(id)
        .bind(description.as_str())
        .execute(pool)
        .await?;
    if updated.rows_affected() == 0 {
        return Ok(false);
    }
    if let Err(e) = search::index_document(pool, index, id).await {
        tracing::warn!(
            document_id = id,
            "description saved but not indexed (run reindex): {e}"
        );
    }
    Ok(true)
}

//! Reading documents back out of Postgres.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::PgPool;

use crate::search::DocumentHit;

/// A document with its metadata and extracted text.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema, sqlx::FromRow)]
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
    pub correspondent: Option<String>,
    /// Person name.
    pub owner: Option<String>,
    pub date_from: Option<NaiveDate>,
    pub date_to: Option<NaiveDate>,
}

/// Documents matching `filter`, newest document date first (undated
/// last), then newest upload.
pub async fn list(
    pool: &PgPool,
    filter: &ListFilter,
    limit: i64,
    offset: i64,
) -> Result<Vec<DocumentHit>, sqlx::Error> {
    sqlx::query_as(
        "SELECT d.id, d.title, d.description, d.original_filename, d.correspondent,
                d.doc_type,
                to_char(d.doc_date, 'YYYY-MM-DD') AS doc_date, p.name AS owner, d.tags,
                d.source, NULL::text AS snippet
         FROM documents d LEFT JOIN people p ON p.id = d.owner_id
         WHERE ($1::text IS NULL OR d.doc_type = $1)
           AND ($2::text IS NULL OR d.correspondent = $2)
           AND ($3::text IS NULL OR p.name = $3)
           AND ($4::date IS NULL OR d.doc_date >= $4)
           AND ($5::date IS NULL OR d.doc_date <= $5)
         ORDER BY d.doc_date DESC NULLS LAST, d.id DESC
         LIMIT $6 OFFSET $7",
    )
    .bind(&filter.doc_type)
    .bind(&filter.correspondent)
    .bind(&filter.owner)
    .bind(filter.date_from)
    .bind(filter.date_to)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

//! Reading documents back out of Postgres.

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use sqlx::PgPool;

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
                d.correspondent, d.doc_type, d.doc_date, p.name AS owner, d.amounts, d.tags,
                d.markdown, d.extraction_method, d.extraction_status, d.extraction_error,
                d.source, d.extra, d.created_at, d.updated_at
         FROM documents d LEFT JOIN people p ON p.id = d.owner_id
         WHERE d.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

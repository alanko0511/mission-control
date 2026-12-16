//! Document ingestion: the one entry point used by the HTTP uploads
//! (`/api/documents`, `/api/v1/documents`, web UI) and the inbox watcher.
//!
//! [`Ingestor::ingest`] deduplicates by SHA-256: identical bytes return the
//! stored document. A new document from a bot or the web UI must meet the
//! rules of [`crate::validation::check_new_document`] (description,
//! amounts), all problems reported at once; inbox drops are exempt
//! ([`Origin`]), and a duplicate gets only the format checks (description
//! length, then [`normalize`]). Then, tracked by an
//! `ingestion_jobs` row, it stores the original, extracts Markdown,
//! inserts the `documents` row and indexes it.
//! Extraction failures do not fail the ingest: the document is kept with
//! `extraction_status = 'failed'` or `'unsupported'` and the reason.
//! A search-index failure is logged only; `reindex` repairs the index.
//!
//! [`Ingestor::reextract`] (host-only CLI `reextract`) runs detection and
//! extraction again for a stored document, from its original, and replaces
//! the stored type and text; the metadata is kept.

use std::sync::Arc;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::description::{Description, DescriptionError};
use crate::digest;
use crate::extract::{ExtractError, Extracted, Extractor, FileKind};
use crate::originals::OriginalsStore;
use crate::search::{self, SearchIndex};
use crate::validation::{self, AmountError, CurrencyError, Rejection};

/// Extraction (especially OCR) is CPU-heavy; cap how many run at once.
const CONCURRENT_EXTRACTIONS: usize = 2;
const MAX_FILENAME_CHARS: usize = 255;

/// Metadata supplied with an upload. Every field is optional.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metadata {
    pub title: Option<String>,
    pub correspondent: Option<String>,
    pub doc_type: Option<String>,
    pub doc_date: Option<NaiveDate>,
    /// Person name; created in `people` if it does not exist yet.
    pub owner: Option<String>,
    pub amounts: Vec<Amount>,
    pub tags: Vec<String>,
}

/// One amount on a document, e.g. `{"label": "total", "amount": "42.50", "currency": "CAD"}`.
/// `amount` is a decimal string so no precision is lost. `currency` is
/// required; it is an `Option` only so that a missing one is rejected as
/// `invalid_currency` rather than as an unreadable form. Stored amounts
/// always have one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Amount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub amount: String,
    #[serde(default)]
    pub currency: Option<String>,
}

/// Where an upload comes from, which decides the rules a new document
/// must meet. A duplicate of stored bytes is never checked against them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A bot or the web UI: see [`validation::check_new_document`].
    Client,
    /// A file dropped in the watched inbox: it has no description or
    /// metadata, so only the file itself is checked.
    Inbox,
}

/// A file to ingest.
#[derive(Debug, Clone)]
pub struct Upload {
    pub filename: String,
    pub bytes: Vec<u8>,
    /// The description, or why there is none (missing, blank or too
    /// long). Required for a new document from a [`Origin::Client`].
    pub description: Result<Description, DescriptionError>,
    pub metadata: Metadata,
    pub origin: Origin,
    /// Who supplied it: a bot name, `ui` or `inbox`.
    pub source: String,
    /// Stored in `documents.extra` (must be a JSON object).
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Ingested {
    pub document_id: i64,
    pub job_id: i64,
    /// True if a document with the same bytes already existed; it is
    /// returned unchanged (the new metadata is ignored), except that a
    /// description supplied with this upload replaces the stored one.
    pub duplicate: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The caller sent something unusable (HTTP 400).
    #[error(transparent)]
    Rejected(#[from] Rejection),
    #[error("cannot store the original: {0}")]
    Storage(#[from] std::io::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// What [`Ingestor::reextract`] stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reextracted {
    pub id: i64,
    pub mime: &'static str,
    pub extraction_method: &'static str,
    pub extraction_status: &'static str,
    pub extraction_error: Option<String>,
    /// Set if the document was updated but could not be re-indexed.
    pub index_problem: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReextractError {
    #[error("no document with id {0}")]
    NotFound(i64),
    #[error("the original of document {id} is missing from ORIGINALS_DIR ({file_ref})")]
    OriginalMissing { id: i64, file_ref: String },
    #[error("cannot read the original: {0}")]
    Storage(#[from] std::io::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

pub struct Ingestor {
    db: PgPool,
    store: OriginalsStore,
    extractor: Arc<dyn Extractor>,
    search: Arc<dyn SearchIndex>,
    extractions: Semaphore,
}

impl Ingestor {
    pub fn new(
        db: PgPool,
        store: OriginalsStore,
        extractor: Arc<dyn Extractor>,
        search: Arc<dyn SearchIndex>,
    ) -> Self {
        Self {
            db,
            store,
            extractor,
            search,
            extractions: Semaphore::new(CONCURRENT_EXTRACTIONS),
        }
    }

    pub fn store(&self) -> &OriginalsStore {
        &self.store
    }

    pub async fn ingest(&self, upload: Upload) -> Result<Ingested, IngestError> {
        let filename = clean_filename(&upload.filename);
        let sha256 = digest::sha256_hex(&upload.bytes);
        let existing = if upload.bytes.is_empty() {
            None
        } else {
            self.find(&sha256).await?
        };
        if !upload.bytes.is_empty() && existing.is_none() && upload.origin == Origin::Client {
            // Every broken rule at once, on the metadata as sent.
            validation::check_new_document(&upload.description, &upload.metadata)?;
        } else if let Err(too_long @ DescriptionError::TooLong(_)) = &upload.description {
            // Never accepted, not even for a duplicate.
            return Err(Rejection::Description(too_long.clone()).into());
        }
        let metadata = normalize(upload.metadata)?;
        if upload.bytes.is_empty() {
            return Err(Rejection::EmptyFile.into());
        }
        let source = upload.source.trim().to_owned();

        let job_id: i64 = sqlx::query_scalar(
            "INSERT INTO ingestion_jobs (status, source, original_filename, attempts, started_at)
             VALUES ('running', $1, $2, 1, now())
             RETURNING id",
        )
        .bind(&source)
        .bind(&filename)
        .fetch_one(&self.db)
        .await?;

        let pending = Pending {
            filename,
            sha256,
            existing,
            bytes: Arc::new(upload.bytes),
            description: upload.description.ok(),
            metadata,
            source,
            extra: upload.extra,
        };
        match self.run(pending).await {
            Ok((document_id, duplicate)) => {
                sqlx::query(
                    "UPDATE ingestion_jobs
                     SET status = 'succeeded', document_id = $2, finished_at = now()
                     WHERE id = $1",
                )
                .bind(job_id)
                .bind(document_id)
                .execute(&self.db)
                .await?;
                Ok(Ingested {
                    document_id,
                    job_id,
                    duplicate,
                })
            }
            Err(e) => {
                let recorded = sqlx::query(
                    "UPDATE ingestion_jobs
                     SET status = 'failed', error = $2, finished_at = now()
                     WHERE id = $1",
                )
                .bind(job_id)
                .bind(e.to_string())
                .execute(&self.db)
                .await;
                if let Err(db) = recorded {
                    tracing::error!(job_id, "cannot mark ingestion job failed: {db}");
                }
                Err(e)
            }
        }
    }

    /// Returns `(document_id, duplicate)`.
    async fn run(&self, upload: Pending) -> Result<(i64, bool), IngestError> {
        let sha256 = upload.sha256;
        if let Some(id) = upload.existing {
            self.apply_description(id, upload.description.as_ref())
                .await?;
            return Ok((id, true));
        }

        let kind = FileKind::detect(&upload.bytes, &upload.filename);
        let file_ref = {
            let (store, sha256, bytes) = (self.store.clone(), sha256.clone(), upload.bytes.clone());
            tokio::task::spawn_blocking(move || store.put(&sha256, &bytes))
                .await
                .map_err(std::io::Error::other)??
        };

        let Outcome {
            markdown,
            method,
            status,
            error,
        } = Outcome::of(self.extract(upload.bytes.clone(), kind).await);
        if let Some(error) = &error {
            tracing::warn!(file = %upload.filename, %sha256, "extraction did not succeed: {error}");
        }

        let metadata = &upload.metadata;
        let owner_id = match &metadata.owner {
            Some(name) => Some(self.person(name).await?),
            None => None,
        };
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO documents (
                 sha256, file_ref, mime, original_filename, size_bytes, title, correspondent,
                 doc_type, doc_date, owner_id, amounts, tags, markdown, extraction_method,
                 extraction_status, extraction_error, source, extra, description)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                     $19)
             -- No conflict target: a racing upload of the same bytes trips both the
             -- sha256 and the file_ref (derived from sha256) unique indexes.
             ON CONFLICT DO NOTHING
             RETURNING id",
        )
        .bind(&sha256)
        .bind(&file_ref)
        .bind(kind.mime(&upload.filename))
        .bind(&upload.filename)
        .bind(i64::try_from(upload.bytes.len()).unwrap_or(i64::MAX))
        .bind(&metadata.title)
        .bind(&metadata.correspondent)
        .bind(&metadata.doc_type)
        .bind(metadata.doc_date)
        .bind(owner_id)
        .bind(sqlx::types::Json(&metadata.amounts))
        .bind(&metadata.tags)
        .bind(&markdown)
        .bind(method)
        .bind(status)
        .bind(&error)
        .bind(&upload.source)
        .bind(sqlx::types::Json(&upload.extra))
        .bind(upload.description.as_ref().map(Description::as_str))
        .fetch_optional(&self.db)
        .await?;

        let Some(id) = inserted else {
            // Lost a race with a concurrent upload of the same bytes.
            let id = self.find(&sha256).await?.ok_or(sqlx::Error::RowNotFound)?;
            self.apply_description(id, upload.description.as_ref())
                .await?;
            return Ok((id, true));
        };
        self.index(id).await;
        Ok((id, false))
    }

    /// A duplicate upload keeps the stored document as it is, except for
    /// the description: one supplied with the upload replaces the stored
    /// one (or fills it in, for inbox drops and documents from before
    /// descriptions existed); without one, the stored description is kept.
    async fn apply_description(
        &self,
        id: i64,
        description: Option<&Description>,
    ) -> Result<(), sqlx::Error> {
        let Some(description) = description else {
            return Ok(());
        };
        let changed = sqlx::query(
            "UPDATE documents SET description = $2
             WHERE id = $1 AND description IS DISTINCT FROM $2",
        )
        .bind(id)
        .bind(description.as_str())
        .execute(&self.db)
        .await?;
        if changed.rows_affected() > 0 {
            self.index(id).await;
        }
        Ok(())
    }

    /// (Re)index a stored document; a failure is logged, `reindex` repairs it.
    async fn index(&self, id: i64) {
        if let Err(e) = search::index_document(&self.db, self.search.as_ref(), id).await {
            tracing::warn!(
                document_id = id,
                "document stored but not indexed (run reindex): {e}"
            );
        }
    }

    /// Re-detect the type of a stored document and extract it again from
    /// its original (host-only admin command `reextract`). Replaces `mime`,
    /// `markdown` and the `extraction_*` columns with the new outcome (a
    /// failed extraction clears the old text, like a failed ingest), keeps
    /// all metadata, then re-indexes the document. An index failure leaves
    /// Postgres updated and is returned in [`Reextracted::index_problem`].
    pub async fn reextract(&self, id: i64) -> Result<Reextracted, ReextractError> {
        let found: Option<(String, String)> =
            sqlx::query_as("SELECT file_ref, original_filename FROM documents WHERE id = $1")
                .bind(id)
                .fetch_optional(&self.db)
                .await?;
        let Some((file_ref, filename)) = found else {
            return Err(ReextractError::NotFound(id));
        };
        let bytes = match tokio::fs::read(self.store.path(&file_ref)?).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ReextractError::OriginalMissing { id, file_ref });
            }
            Err(e) => return Err(e.into()),
        };
        let kind = FileKind::detect(&bytes, &filename);
        let outcome = Outcome::of(self.extract(Arc::new(bytes), kind).await);
        let mime = kind.mime(&filename);
        sqlx::query(
            "UPDATE documents
             SET mime = $2, markdown = $3, extraction_method = $4, extraction_status = $5,
                 extraction_error = $6
             WHERE id = $1",
        )
        .bind(id)
        .bind(mime)
        .bind(&outcome.markdown)
        .bind(outcome.method)
        .bind(outcome.status)
        .bind(&outcome.error)
        .execute(&self.db)
        .await?;
        let index_problem = search::index_document(&self.db, self.search.as_ref(), id)
            .await
            .err()
            .map(|e| e.to_string());
        Ok(Reextracted {
            id,
            mime,
            extraction_method: outcome.method,
            extraction_status: outcome.status,
            extraction_error: outcome.error,
            index_problem,
        })
    }

    async fn extract(
        &self,
        bytes: Arc<Vec<u8>>,
        kind: FileKind,
    ) -> Result<Extracted, ExtractError> {
        // Nothing closes the semaphore, so this error cannot happen; it is
        // reported like any other extraction failure.
        let _permit = self
            .extractions
            .acquire()
            .await
            .map_err(|e| ExtractError::Failed(format!("extraction queue unavailable: {e}")))?;
        let extractor = self.extractor.clone();
        tokio::task::spawn_blocking(move || extractor.extract(&bytes, kind))
            .await
            .unwrap_or_else(|e| Err(ExtractError::Failed(format!("extractor crashed: {e}"))))
    }

    async fn find(&self, sha256: &str) -> Result<Option<i64>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM documents WHERE sha256 = $1")
            .bind(sha256)
            .fetch_optional(&self.db)
            .await
    }

    /// Id of the person called `name`, created if needed.
    async fn person(&self, name: &str) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(
            "INSERT INTO people (name) VALUES ($1)
             ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name
             RETURNING id",
        )
        .bind(name)
        .fetch_one(&self.db)
        .await
    }
}

/// An extraction result as stored in `documents`.
struct Outcome {
    markdown: Option<String>,
    method: &'static str,
    status: &'static str,
    error: Option<String>,
}

impl Outcome {
    fn of(extraction: Result<Extracted, ExtractError>) -> Self {
        let (markdown, method, status, error) = match extraction {
            Ok(Extracted { markdown, method }) => {
                (Some(markdown), method.as_str(), "succeeded", None)
            }
            Err(ExtractError::Unsupported(reason)) => (
                None,
                "none",
                "unsupported",
                Some(format!("unsupported: {reason}")),
            ),
            Err(ExtractError::Failed(reason)) => (None, "none", "failed", Some(reason)),
        };
        Self {
            markdown,
            method,
            status,
            error,
        }
    }
}

struct Pending {
    filename: String,
    sha256: String,
    /// The stored document with the same bytes, found before the job.
    existing: Option<i64>,
    bytes: Arc<Vec<u8>>,
    description: Option<Description>,
    metadata: Metadata,
    source: String,
    extra: serde_json::Map<String, serde_json::Value>,
}

/// Keep only the final path component, without control characters, so a
/// client-supplied name is safe to display and to use as a download name.
pub fn clean_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_FILENAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "upload".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Trim text fields (blank becomes unset), dedupe tags, check the format
/// of amounts and currencies. These checks apply to duplicates too, as
/// they did before the required-field rules existed. Public so the `mc`
/// tests can hold mc's local checks to the server's, in-process.
pub fn normalize(metadata: Metadata) -> Result<Metadata, Rejection> {
    let text = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let mut tags: Vec<String> = Vec::new();
    for tag in metadata.tags {
        let tag = tag.trim();
        if !tag.is_empty() && !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_owned());
        }
    }
    let amounts = metadata
        .amounts
        .into_iter()
        .map(|amount| {
            let value = amount.amount.trim();
            if !validation::is_decimal(value) {
                return Err(Rejection::InvalidAmount(AmountError::NotDecimal(
                    value.to_owned(),
                )));
            }
            let raw = amount
                .currency
                .ok_or(Rejection::InvalidCurrency(CurrencyError::Missing))?;
            let currency = validation::currency_code(&raw)
                .ok_or(Rejection::InvalidCurrency(CurrencyError::NotIso(raw)))?;
            Ok(Amount {
                label: text(amount.label),
                amount: value.to_owned(),
                currency: Some(currency),
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(Metadata {
        title: text(metadata.title),
        correspondent: text(metadata.correspondent),
        doc_type: text(metadata.doc_type),
        doc_date: metadata.doc_date,
        owner: text(metadata.owner),
        amounts,
        tags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames_lose_paths_and_control_characters() {
        assert_eq!(clean_filename("statement.pdf"), "statement.pdf");
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename("C:\\scans\\Bill 03.pdf"), "Bill 03.pdf");
        assert_eq!(clean_filename("evil\r\nname.pdf"), "evilname.pdf");
        for empty in ["", "   ", "dir/", "..", "/"] {
            assert_eq!(clean_filename(empty), "upload", "{empty:?}");
        }
        assert_eq!(clean_filename(&"a".repeat(300)).chars().count(), 255);
    }

    #[test]
    fn metadata_is_trimmed_and_deduplicated() {
        let metadata = normalize(Metadata {
            title: Some("  ".into()),
            correspondent: Some(" Example Utility ".into()),
            tags: vec![" bills ".into(), "bills".into(), "".into(), "2026".into()],
            amounts: vec![Amount {
                label: Some(" total ".into()),
                amount: " 42.50 ".into(),
                currency: Some("cad".into()),
            }],
            ..Metadata::default()
        })
        .unwrap();
        assert_eq!(metadata.title, None);
        assert_eq!(metadata.correspondent.as_deref(), Some("Example Utility"));
        assert_eq!(metadata.tags, ["bills", "2026"]);
        assert_eq!(
            metadata.amounts,
            [Amount {
                label: Some("total".into()),
                amount: "42.50".into(),
                currency: Some("CAD".into())
            }]
        );
    }

    #[test]
    fn bad_amounts_and_currencies_are_rejected() {
        for (amount, currency, code) in [
            ("12,50", Some("CAD"), "invalid_amount"),
            ("12.50", Some("dollars"), "invalid_currency"),
            ("1", Some("C1D"), "invalid_currency"),
            ("1", None, "invalid_currency"),
        ] {
            let result = normalize(Metadata {
                amounts: vec![Amount {
                    label: None,
                    amount: amount.into(),
                    currency: currency.map(str::to_owned),
                }],
                ..Metadata::default()
            });
            assert_eq!(
                result.map_err(|e| e.code().as_str()),
                Err(code),
                "{amount} {currency:?}"
            );
        }
    }

    #[test]
    fn metadata_json_shape() {
        let metadata: Metadata = serde_json::from_value(serde_json::json!({
            "doc_date": "2026-03-31",
            "amounts": [{"amount": "10", "currency": "EUR"}],
            "tags": ["a"]
        }))
        .unwrap();
        assert_eq!(metadata.doc_date, NaiveDate::from_ymd_opt(2026, 3, 31));
        assert!(serde_json::from_value::<Metadata>(serde_json::json!({"bogus": 1})).is_err());
    }
}

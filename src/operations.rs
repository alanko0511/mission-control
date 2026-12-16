//! Operations behind the bot-facing REST API: `/api/v1`
//! (`crate::http::v1`, used by the `mc` client) and the original
//! `/api/documents` endpoints. The handlers are thin adapters over these
//! functions, so they return the same data.

use serde::{Deserialize, Serialize};

use crate::description::{Description, DescriptionError};
use crate::documents::{self, Document, DocumentSummary};
use crate::http::AppState;
use crate::ingest::{IngestError, Ingested, Metadata, Origin, Upload};
use crate::listing::{ListError, Page, check_limit};
use crate::records::{self, NewRecord, Record, RecordsError, Upserted};
use crate::search::{DocumentHit, SearchError, SearchRequest, Target};
use crate::tokens::Bot;

/// A document with its linked records and its page in the web UI.
#[derive(Debug, Serialize)]
pub struct DocumentView {
    #[serde(flatten)]
    pub document: Document,
    /// The document's page in the web UI (original file next to its text).
    pub url: String,
    /// Records linked to this document, as `GET /api/v1/records` lists them.
    pub records: Vec<Record>,
}

/// Link to a document's page in the web UI.
pub fn document_url(state: &AppState, id: i64) -> String {
    format!("{}/documents/{id}", state.public_base_url)
}

/// One document with its records; `None` if there is no document `id`.
pub async fn get_document(state: &AppState, id: i64) -> Result<Option<DocumentView>, sqlx::Error> {
    let Some(document) = documents::get(&state.db, id).await? else {
        return Ok(None);
    };
    let records = records::for_document(&state.db, document.id).await?;
    Ok(Some(DocumentView {
        url: document_url(state, document.id),
        document,
        records,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    /// Words to look for (typo-tolerant). Empty matches everything.
    #[serde(default)]
    pub query: String,
    /// documents, records or all (default).
    #[serde(default)]
    pub target: Target,
    /// Document type (e.g. "bill") or record kind (e.g. "transaction").
    #[serde(default, rename = "type")]
    pub r#type: Option<String>,
    /// Who supplied it (bot name, "inbox", "ui").
    #[serde(default)]
    pub source: Option<String>,
    /// Earliest document date / record date, YYYY-MM-DD.
    #[serde(default)]
    pub date_from: Option<chrono::NaiveDate>,
    /// Latest document date / record date, YYYY-MM-DD (inclusive).
    #[serde(default)]
    pub date_to: Option<chrono::NaiveDate>,
    /// Smallest amount (records: the amount; documents: any of their amounts).
    #[serde(default)]
    pub amount_min: Option<f64>,
    /// Largest amount.
    #[serde(default)]
    pub amount_max: Option<f64>,
    /// Hits per index, 1 to [`crate::listing::MAX_LIMIT`] (default 20);
    /// anything else is rejected, as in the lists.
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct DocumentHitView {
    #[serde(flatten)]
    pub hit: DocumentHit,
    /// The document's page in the web UI.
    pub url: String,
}

#[derive(Debug, Serialize)]
pub struct SearchView {
    pub documents: Vec<DocumentHitView>,
    /// Record hits as `GET /api/v1/records` lists them (exact decimal
    /// amounts), in the index's order.
    pub records: Vec<Record>,
}

#[derive(Debug, thiserror::Error)]
pub enum SearchFailed {
    #[error(transparent)]
    Invalid(#[from] ListError),
    #[error(transparent)]
    Index(#[from] SearchError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Run a search; document hits get their page URL. Record hits are read
/// back from Postgres, so they carry the exact decimal amount rather than
/// the index's float, and none of the index's internal fields.
pub async fn search(state: &AppState, params: SearchParams) -> Result<SearchView, SearchFailed> {
    let limit = check_limit(params.limit, SearchRequest::DEFAULT_LIMIT as i64)?;
    let request = SearchRequest {
        query: params.query,
        target: params.target,
        r#type: params.r#type,
        source: params.source,
        correspondent: None,
        owner: None,
        date_from: params.date_from,
        date_to: params.date_to,
        amount_min: params.amount_min,
        amount_max: params.amount_max,
        limit: limit as usize,
    };
    let results = state.search.search(&request).await?;
    let record_ids: Vec<i64> = results.records.iter().map(|r| r.id).collect();
    Ok(SearchView {
        documents: results
            .documents
            .into_iter()
            .map(|hit| DocumentHitView {
                url: document_url(state, hit.id),
                hit,
            })
            .collect(),
        records: records::by_ids(&state.db, &record_ids).await?,
    })
}

/// A file uploaded by a bot (`POST /api/documents` or `/api/v1/documents`).
pub struct BotUpload {
    pub filename: String,
    pub bytes: Vec<u8>,
    /// The description, or why there is none (missing, blank or too long).
    pub description: Result<Description, DescriptionError>,
    pub metadata: Metadata,
    /// The document's source; blank or `None` means the bot's name.
    pub source: Option<String>,
}

/// What [`upload_document`] stored (or found, for a duplicate).
pub struct Uploaded {
    pub ingested: Ingested,
    pub document: Document,
}

/// Ingest a bot's upload: the source defaults to the bot's name and the
/// bot is recorded as `extra.uploaded_by`.
pub async fn upload_document(
    state: &AppState,
    bot: &Bot,
    upload: BotUpload,
) -> Result<Uploaded, IngestError> {
    let source = upload
        .source
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| bot.name.clone());
    let mut extra = serde_json::Map::new();
    extra.insert("uploaded_by".into(), bot.name.clone().into());
    let ingested = state
        .ingestor
        .ingest(Upload {
            filename: upload.filename,
            bytes: upload.bytes,
            description: upload.description,
            metadata: upload.metadata,
            origin: Origin::Client,
            source,
            extra,
        })
        .await?;
    let document = documents::get(&state.db, ingested.document_id)
        .await?
        .ok_or(IngestError::Database(sqlx::Error::RowNotFound))?;
    Ok(Uploaded { ingested, document })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddRecordsParams {
    /// Up to 1000 records. Each is upserted by (source, external_id).
    pub records: Vec<NewRecord>,
}

#[derive(Debug, Serialize)]
pub struct AddRecordsResult {
    /// One entry per submitted record, in order.
    pub records: Vec<Upserted>,
}

/// Upsert a batch of records (all-or-nothing, idempotent on
/// `source + external_id`); `source` defaults to the bot's name.
pub async fn add_records(
    state: &AppState,
    bot: &Bot,
    params: AddRecordsParams,
) -> Result<AddRecordsResult, RecordsError> {
    let records =
        records::upsert(&state.db, state.search.as_ref(), &bot.name, params.records).await?;
    Ok(AddRecordsResult { records })
}

#[derive(Debug, Serialize)]
pub struct DocumentSummaryView {
    #[serde(flatten)]
    pub document: DocumentSummary,
    /// The document's page in the web UI.
    pub url: String,
}

/// One page of documents (`GET /api/v1/documents`).
#[derive(Debug, Serialize)]
pub struct DocumentList {
    pub documents: Vec<DocumentSummaryView>,
    /// Documents in this page.
    pub count: usize,
    #[serde(flatten)]
    pub page: Page,
}

/// Documents matching `params`, one page, each with its page URL.
pub async fn list_documents(
    state: &AppState,
    params: documents::ListParams,
) -> Result<DocumentList, ListError> {
    let (filter, sort, page) = params.parse()?;
    let documents: Vec<DocumentSummaryView> =
        documents::list_sorted(&state.db, &filter, sort, page.limit, page.offset)
            .await?
            .into_iter()
            .map(|document| DocumentSummaryView {
                url: document_url(state, document.id),
                document,
            })
            .collect();
    Ok(DocumentList {
        count: documents.len(),
        documents,
        page,
    })
}

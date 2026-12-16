//! The REST API for bots and the `mc` client under `/api/v1`.
//!
//! Same bearer tokens and scopes as the rest of the bot API (see
//! [`super::auth`]); every error has the shape in [`error`]. Handlers are
//! thin adapters over [`crate::operations`] (shared with `/api/documents`)
//! and over the read-only list and report services ([`crate::records`],
//! [`crate::documents`], [`crate::reports`]; paging in [`crate::listing`]).
//! There is deliberately no SQL endpoint: those services run fixed,
//! parameterized SQL.

pub mod error;
mod extract;

use axum::extract::{DefaultBodyLimit, Multipart, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{get, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use super::AppState;
use super::original::{self, Disposition, OriginalError};
use super::upload_form::{self, Fields, UploadForm};
use crate::description::Description;
use crate::documents::{self, Document};
use crate::operations::{
    self, AddRecordsParams, AddRecordsResult, BotUpload, DocumentList, DocumentView, SearchFailed,
    SearchParams, SearchView,
};
use crate::records::{self, AccountList, RecordList};
use crate::reports::{self, Balances, Monthly, Spending};
use crate::tokens::Scope;
use error::V1Error;
use extract::{AnyToken, Path, Query, Read, Write};

/// `upload_limit` caps the whole multipart body of an upload.
pub fn routes(upload_limit: usize) -> Router<AppState> {
    Router::new()
        .route("/whoami", get(whoami))
        .route("/search", get(search))
        .route(
            "/documents",
            axum::routing::post(upload)
                .layer(DefaultBodyLimit::max(upload_limit))
                .get(list_documents),
        )
        .route("/documents/{id}", get(get_document))
        .route("/documents/{id}/file", get(download))
        .route("/documents/{id}/description", put(set_description))
        .route("/records", get(list_records).post(add_records))
        .route("/accounts", get(list_accounts))
        .route("/reports/spending", get(spending))
        .route("/reports/monthly", get(monthly))
        .route("/reports/balances", get(balances))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
}

async fn method_not_allowed() -> V1Error {
    V1Error::MethodNotAllowed
}

async fn not_found() -> V1Error {
    V1Error::NotFound("no such endpoint".into())
}

#[derive(Debug, Serialize)]
struct WhoAmI {
    /// The bot's configured name (never the token).
    name: String,
    /// "read", "write" or "read/write".
    scope: String,
    scopes: Vec<&'static str>,
}

/// `GET /api/v1/whoami`: the calling token's bot name and scopes. Any
/// valid token may ask, whatever its scopes.
async fn whoami(AnyToken(bot): AnyToken) -> Json<WhoAmI> {
    // Stored sorted, so "read" comes before "write".
    let scopes: Vec<&'static str> = bot.scopes.iter().copied().map(Scope::as_str).collect();
    Json(WhoAmI {
        name: bot.name,
        scope: scopes.join("/"),
        scopes,
    })
}

/// `GET /api/v1/search`: full-text search with its parameters in
/// the query string (`query`, `target`, `type`, `source`, `date_from`,
/// `date_to`, `amount_min`, `amount_max`, `limit` 1 to 500).
async fn search(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchView>, V1Error> {
    operations::search(&state, params)
        .await
        .map(Json)
        .map_err(|e| match e {
            SearchFailed::Invalid(e) => e.into(),
            other => V1Error::internal(other),
        })
}

/// `GET /api/v1/documents/{id}`: metadata, description, Markdown, linked
/// records and page URL.
async fn get_document(
    State(state): State<AppState>,
    _: Read,
    Path(id): Path<i64>,
) -> Result<Json<DocumentView>, V1Error> {
    operations::get_document(&state, id)
        .await?
        .map(Json)
        .ok_or_else(|| V1Error::document_not_found(id))
}

/// Lowercase hex SHA-256 of the downloaded bytes.
const CONTENT_SHA256: HeaderName = HeaderName::from_static("x-content-sha256");

/// `GET /api/v1/documents/{id}/file`: the original file, streamed as an
/// attachment with its stored type and name. `X-Content-SHA256` is the
/// document's `sha256`, which is the hash of exactly these bytes (the
/// store is content-addressed by it), so no extra pass over the file.
async fn download(
    State(state): State<AppState>,
    _: Read,
    Path(id): Path<i64>,
) -> Result<Response, V1Error> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or_else(|| V1Error::document_not_found(id))?;
    let mut response = original::respond(
        state.ingestor.store(),
        &document,
        &document.mime,
        Disposition::Attachment,
    )
    .await
    .map_err(|e| match e {
        OriginalError::Missing(detail) => {
            tracing::warn!(document_id = id, "original missing: {detail}");
            V1Error::OriginalMissing(id)
        }
        OriginalError::Unreadable(detail) => V1Error::Internal(detail),
    })?;
    if let Ok(sha256) = HeaderValue::from_str(&document.sha256) {
        response.headers_mut().insert(CONTENT_SHA256, sha256);
    }
    Ok(response)
}

#[derive(Debug, Serialize)]
struct UploadView {
    /// The stored document; for a duplicate, the existing one.
    id: i64,
    /// True if these bytes were already stored: the existing document is
    /// returned unchanged (a description sent with it replaces the stored one).
    duplicate: bool,
    job_id: i64,
    /// The document's page in the web UI.
    url: String,
    document: Document,
}

/// `POST /api/v1/documents`: the multipart upload form of
/// `POST /api/documents` (see [`upload_form`]). 201 for a new document,
/// 200 for identical bytes already stored.
async fn upload(
    State(state): State<AppState>,
    Write(bot): Write,
    form: Multipart,
) -> Result<(StatusCode, Json<UploadView>), V1Error> {
    let UploadForm {
        filename,
        bytes,
        description,
        metadata,
        source_bot,
    } = upload_form::read(form, state.max_upload_bytes, Fields::WithSourceBot).await?;
    let uploaded = operations::upload_document(
        &state,
        &bot,
        BotUpload {
            filename,
            bytes,
            description,
            metadata,
            source: source_bot,
        },
    )
    .await?;
    let status = if uploaded.ingested.duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let id = uploaded.document.id;
    Ok((
        status,
        Json(UploadView {
            id,
            duplicate: uploaded.ingested.duplicate,
            job_id: uploaded.ingested.job_id,
            url: operations::document_url(&state, id),
            document: uploaded.document,
        }),
    ))
}

/// Body of `PUT /api/v1/documents/{id}/description`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DescriptionBody {
    // `Option` so a missing value gets the same message as a blank one.
    description: Option<String>,
}

/// `PUT /api/v1/documents/{id}/description`, JSON `{"description": "..."}`:
/// replace the description, re-index, and return the document as
/// `GET /api/v1/documents/{id}` does.
async fn set_description(
    State(state): State<AppState>,
    _: Write,
    Path(id): Path<i64>,
    extract::Json(body): extract::Json<DescriptionBody>,
) -> Result<Json<DocumentView>, V1Error> {
    let description = Description::required(body.description.as_deref())
        .map_err(|e| V1Error::invalid(e.to_string()))?;
    if !documents::set_description(&state.db, state.search.as_ref(), id, &description).await? {
        return Err(V1Error::document_not_found(id));
    }
    operations::get_document(&state, id)
        .await?
        .map(Json)
        .ok_or_else(|| V1Error::document_not_found(id))
}

/// `POST /api/v1/records`, JSON `{"records": [...]}`: one
/// batch (at most 1000 records, all-or-nothing, idempotent
/// on `source + external_id`). Returns one `{id, source, external_id,
/// status}` per record, in order; `status` is inserted, updated or
/// unchanged. An invalid record is a 400 naming `records[<index>]`
/// (`amounts_required`, `invalid_amount`, `invalid_currency` or
/// `invalid_request`), and nothing is written.
async fn add_records(
    State(state): State<AppState>,
    Write(bot): Write,
    extract::Json(params): extract::Json<AddRecordsParams>,
) -> Result<Json<AddRecordsResult>, V1Error> {
    Ok(Json(operations::add_records(&state, &bot, params).await?))
}

/// `GET /api/v1/records`: stored records, filtered and paged (see
/// [`records::ListParams`]).
async fn list_records(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<records::ListParams>,
) -> Result<Json<RecordList>, V1Error> {
    Ok(Json(records::list(&state.db, params).await?))
}

/// `GET /api/v1/accounts`: every account with its record count and first
/// and last record date, by institution and name (`limit`, `offset`).
async fn list_accounts(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<records::AccountParams>,
) -> Result<Json<AccountList>, V1Error> {
    Ok(Json(records::accounts(&state.db, params).await?))
}

/// `GET /api/v1/documents`: document metadata (no text), filtered, sorted
/// and paged (see [`documents::ListParams`]), each with its page URL.
async fn list_documents(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<documents::ListParams>,
) -> Result<Json<DocumentList>, V1Error> {
    Ok(Json(operations::list_documents(&state, params).await?))
}

/// `GET /api/v1/reports/spending`: money out per counterparty and currency
/// (see [`reports::spending`]).
async fn spending(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<reports::SpendingParams>,
) -> Result<Json<Spending>, V1Error> {
    Ok(Json(reports::spending(&state.db, params).await?))
}

/// `GET /api/v1/reports/monthly`: one kind's totals per month and currency
/// (see [`reports::monthly`]).
async fn monthly(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<reports::MonthlyParams>,
) -> Result<Json<Monthly>, V1Error> {
    Ok(Json(reports::monthly(&state.db, params).await?))
}

/// `GET /api/v1/reports/balances`: the latest balance per account and
/// currency as of a date (see [`reports::balances`]).
async fn balances(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<reports::BalancesParams>,
) -> Result<Json<Balances>, V1Error> {
    Ok(Json(reports::balances(&state.db, params).await?))
}

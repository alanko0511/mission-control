//! The REST API for bots and the `mc` client under `/api/v1`.
//!
//! Same bearer tokens and scopes as the rest of the bot API (see
//! [`super::auth`]); every error has the shape in [`error`]. Handlers are
//! thin adapters over [`crate::operations`], which the MCP tools share.

pub mod error;
mod extract;

use axum::extract::State;
use axum::http::{HeaderName, HeaderValue};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};

use super::AppState;
use super::original::{self, Disposition, OriginalError};
use crate::documents;
use crate::operations::{self, DocumentView, SearchParams, SearchView};
use error::V1Error;
use extract::{Path, Query, Read};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/search", get(search))
        .route("/documents/{id}", get(get_document))
        .route("/documents/{id}/file", get(download))
        .fallback(not_found)
}

async fn not_found() -> V1Error {
    V1Error::NotFound("no such endpoint".into())
}

/// `GET /api/v1/search`: the MCP `search` tool with its parameters in
/// the query string (`query`, `target`, `type`, `source`, `date_from`,
/// `date_to`, `amount_min`, `amount_max`, `limit`).
async fn search(
    State(state): State<AppState>,
    _: Read,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchView>, V1Error> {
    operations::search(&state, params)
        .await
        .map(Json)
        .map_err(V1Error::internal)
}

/// `GET /api/v1/documents/{id}`: metadata, description, Markdown, linked
/// records and page URL (the MCP `get_document` result).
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

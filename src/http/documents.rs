//! Bot API for documents: upload, metadata and the original file.

use axum::Json;
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Serialize;

use super::AppState;
use super::auth::{Authorized, ReadAccess, WriteAccess};
use super::error::ApiError;
use super::original::{self, Disposition};
use super::upload_form::{self, Fields, UploadForm};
use crate::documents::{self, Document};
use crate::ingest::Upload;

#[derive(Debug, Serialize)]
pub struct UploadResponse {
    pub document: Document,
    /// True if these bytes were already stored; the existing document is
    /// returned and the submitted metadata is ignored (a missing stored
    /// description is filled in from this upload).
    pub duplicate: bool,
    pub job_id: i64,
}

/// `POST /api/documents`, multipart form:
/// `file` and `description` (required) plus optional text fields `title`, `correspondent`,
/// `doc_type`, `doc_date` (YYYY-MM-DD), `owner`, `amounts` (JSON array of
/// `{"label", "amount", "currency"}`), `tags` (repeatable, or
/// comma-separated) and `source_bot` (defaults to the token's bot name).
pub async fn upload(
    State(state): State<AppState>,
    Authorized(bot): WriteAccess,
    form: Multipart,
) -> Result<(StatusCode, Json<UploadResponse>), ApiError> {
    let UploadForm {
        filename,
        bytes,
        description,
        metadata,
        source_bot,
    } = upload_form::read(form, state.max_upload_bytes, Fields::WithSourceBot)
        .await
        .map_err(|e| ApiError::Status(e.status, e.message))?;
    let source = source_bot
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| bot.name.clone());
    let mut extra = serde_json::Map::new();
    extra.insert("uploaded_by".into(), bot.name.into());

    let ingested = state
        .ingestor
        .ingest(Upload {
            filename,
            bytes,
            description: Some(description),
            metadata,
            source,
            extra,
        })
        .await?;
    let document = documents::get(&state.db, ingested.document_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let status = if ingested.duplicate {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(UploadResponse {
            document,
            duplicate: ingested.duplicate,
            job_id: ingested.job_id,
        }),
    ))
}

/// `GET /api/documents/{id}`: metadata and extracted Markdown.
pub async fn get(
    State(state): State<AppState>,
    _: ReadAccess,
    Path(id): Path<i64>,
) -> Result<Json<Document>, ApiError> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Json(document))
}

/// `GET /api/documents/{id}/original`: the stored file, streamed.
pub async fn original(
    State(state): State<AppState>,
    _: ReadAccess,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    original::respond(
        state.ingestor.store(),
        &document,
        &document.mime,
        Disposition::Inline,
    )
    .await
    .map_err(ApiError::Internal)
}

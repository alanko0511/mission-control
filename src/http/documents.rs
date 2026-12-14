//! Bot API for documents: upload, metadata and the original file.

use axum::Json;
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use chrono::NaiveDate;
use serde::Serialize;

use super::AppState;
use super::auth::{Authorized, ReadAccess, WriteAccess};
use super::error::ApiError;
use super::original::{self, Disposition};
use crate::documents::{self, Document};
use crate::ingest::{Amount, Metadata, Upload};

#[derive(Debug, Serialize)]
pub struct UploadResponse {
    pub document: Document,
    /// True if these bytes were already stored; the existing document is
    /// returned and the submitted metadata is ignored.
    pub duplicate: bool,
    pub job_id: i64,
}

/// `POST /api/documents`, multipart form:
/// `file` (required) plus optional text fields `title`, `correspondent`,
/// `doc_type`, `doc_date` (YYYY-MM-DD), `owner`, `amounts` (JSON array of
/// `{"label", "amount", "currency"}`), `tags` (repeatable, or
/// comma-separated) and `source_bot` (defaults to the token's bot name).
pub async fn upload(
    State(state): State<AppState>,
    Authorized(bot): WriteAccess,
    mut form: Multipart,
) -> Result<(StatusCode, Json<UploadResponse>), ApiError> {
    let mut file: Option<(String, Vec<u8>)> = None;
    let mut metadata = Metadata::default();
    let mut source_bot = None;

    while let Some(field) = form.next_field().await.map_err(multipart_error)? {
        let name = field.name().unwrap_or_default().to_owned();
        if name == "file" {
            if file.is_some() {
                return Err(ApiError::BadRequest("only one file per upload".into()));
            }
            let filename = field.file_name().unwrap_or("upload").to_owned();
            let bytes = field.bytes().await.map_err(multipart_error)?;
            if bytes.len() > state.max_upload_bytes {
                return Err(ApiError::Status(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("the file is larger than {} bytes", state.max_upload_bytes),
                ));
            }
            file = Some((filename, bytes.to_vec()));
            continue;
        }
        let value = field.text().await.map_err(multipart_error)?;
        match name.as_str() {
            "title" => metadata.title = Some(value),
            "correspondent" => metadata.correspondent = Some(value),
            "doc_type" => metadata.doc_type = Some(value),
            "owner" => metadata.owner = Some(value),
            "source_bot" => source_bot = Some(value),
            "doc_date" => metadata.doc_date = parse_date(&value)?,
            "amounts" => metadata.amounts = parse_amounts(&value)?,
            "tags" => metadata
                .tags
                .extend(value.split(',').map(|tag| tag.to_owned())),
            other => return Err(ApiError::BadRequest(format!("unknown field {other:?}"))),
        }
    }
    let (filename, bytes) =
        file.ok_or_else(|| ApiError::BadRequest("missing the \"file\" field".into()))?;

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

fn multipart_error(e: axum::extract::multipart::MultipartError) -> ApiError {
    ApiError::Status(e.status(), e.body_text())
}

fn parse_date(value: &str) -> Result<Option<NaiveDate>, ApiError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| ApiError::BadRequest(format!("doc_date {value:?} is not YYYY-MM-DD")))
}

fn parse_amounts(value: &str) -> Result<Vec<Amount>, ApiError> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(value).map_err(|e| {
        ApiError::BadRequest(format!(
            "amounts must be a JSON array of {{\"label\", \"amount\", \"currency\"}}: {e}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_amounts() {
        assert_eq!(parse_date(" ").unwrap(), None);
        assert_eq!(
            parse_date("2026-02-28").unwrap(),
            NaiveDate::from_ymd_opt(2026, 2, 28)
        );
        assert!(parse_date("28/02/2026").is_err());
        assert_eq!(
            parse_amounts(r#"[{"amount": "1.00", "currency": "CAD"}]"#).unwrap()[0].amount,
            "1.00"
        );
        assert!(parse_amounts(r#"{"amount": "1"}"#).is_err());
    }
}

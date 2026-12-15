//! The multipart upload form shared by the bot API and the web UI.
//!
//! Fields: `file` (required, one), `description` (a short plain-text
//! summary, see [`Description`]; required for a new document, which
//! [`crate::ingest`] checks after looking for a duplicate, so here only a
//! too-long one is refused) plus optional text fields `title`,
//! `correspondent`, `doc_type`, `doc_date` (YYYY-MM-DD), `owner`, `amounts`
//! (JSON array of `{"label", "amount", "currency"}`), `tags` (repeatable,
//! or comma-separated) and, for bots only, `source_bot`. Unknown fields are
//! rejected so typos do not silently drop metadata.

use axum::extract::Multipart;
use axum::extract::multipart::MultipartError;
use axum::http::StatusCode;
use chrono::NaiveDate;

use crate::description::{Description, DescriptionError};
use crate::ingest::{Amount, Metadata};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fields {
    /// The bot API: `source_bot` is accepted.
    WithSourceBot,
    /// The web UI: the source is always `ui`.
    Metadata,
}

#[derive(Debug)]
pub struct UploadForm {
    pub filename: String,
    pub bytes: Vec<u8>,
    /// The description, or why there is none (missing or blank).
    pub description: Result<Description, DescriptionError>,
    pub metadata: Metadata,
    pub source_bot: Option<String>,
}

/// Why a form was rejected: a client error status and a message for the user.
#[derive(Debug)]
pub struct FormError {
    pub status: StatusCode,
    pub message: String,
}

fn bad_request(message: impl Into<String>) -> FormError {
    FormError {
        status: StatusCode::BAD_REQUEST,
        message: message.into(),
    }
}

impl From<MultipartError> for FormError {
    fn from(e: MultipartError) -> Self {
        FormError {
            status: e.status(),
            message: e.body_text(),
        }
    }
}

/// Read the form; a file over `max_file_bytes` is a 413.
pub async fn read(
    mut form: Multipart,
    max_file_bytes: usize,
    fields: Fields,
) -> Result<UploadForm, FormError> {
    let mut file: Option<(String, Vec<u8>)> = None;
    let mut metadata = Metadata::default();
    let mut source_bot = None;
    let mut description = None;

    while let Some(field) = form.next_field().await? {
        let name = field.name().unwrap_or_default().to_owned();
        if name == "file" {
            if file.is_some() {
                return Err(bad_request("only one file per upload"));
            }
            let filename = field.file_name().unwrap_or("upload").to_owned();
            let bytes = field.bytes().await?;
            if bytes.len() > max_file_bytes {
                return Err(FormError {
                    status: StatusCode::PAYLOAD_TOO_LARGE,
                    message: format!("the file is larger than {max_file_bytes} bytes"),
                });
            }
            file = Some((filename, bytes.to_vec()));
            continue;
        }
        let value = field.text().await?;
        match name.as_str() {
            "description" => description = Some(value),
            "title" => metadata.title = Some(value),
            "correspondent" => metadata.correspondent = Some(value),
            "doc_type" => metadata.doc_type = Some(value),
            "owner" => metadata.owner = Some(value),
            "source_bot" if fields == Fields::WithSourceBot => source_bot = Some(value),
            "doc_date" => metadata.doc_date = parse_date(&value)?,
            "amounts" => metadata.amounts = parse_amounts(&value)?,
            "tags" => metadata
                .tags
                .extend(value.split(',').map(|tag| tag.to_owned())),
            other => return Err(bad_request(format!("unknown field {other:?}"))),
        }
    }
    let (filename, bytes) = file.ok_or_else(|| bad_request("missing the \"file\" field"))?;
    let description = match Description::required(description.as_deref()) {
        Err(too_long @ DescriptionError::TooLong(_)) => {
            return Err(bad_request(too_long.to_string()));
        }
        other => other,
    };
    Ok(UploadForm {
        filename,
        bytes,
        description,
        metadata,
        source_bot,
    })
}

fn parse_date(value: &str) -> Result<Option<NaiveDate>, FormError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| bad_request(format!("doc_date {value:?} is not YYYY-MM-DD")))
}

fn parse_amounts(value: &str) -> Result<Vec<Amount>, FormError> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(value).map_err(|e| {
        bad_request(format!(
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

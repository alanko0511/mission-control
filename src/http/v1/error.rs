//! The one error shape of `/api/v1`:
//!
//! ```json
//! {"error": {"code": "not_found", "message": "document 7 not found"}}
//! ```
//!
//! `code` is stable and meant for programs; `message` is for people and may
//! change. Codes and statuses:
//!
//! | code | status | when |
//! |---|---|---|
//! | `unauthorized` | 401 | missing, unknown or revoked bearer token |
//! | `forbidden` | 403 | the token lacks the scope |
//! | `not_found` | 404 | unknown document id or unknown `/api/v1` path |
//! | `method_not_allowed` | 405 | the path exists but not with this method |
//! | `invalid_request` | 400 (or the 4xx axum chose, e.g. 415) | bad parameters or body |
//! | `description_required` | 400 | a new document uploaded without a (non-blank) description |
//! | `amounts_required` | 400 | a new bill, invoice or receipt without an amount, a new statement without its closing balance, or a record of a kind that needs an amount without one |
//! | `invalid_amount` | 400 | an amount that is not a decimal number, or has more than 4 decimal places or 15 digits before the point |
//! | `invalid_currency` | 400 | a currency that is not a 3-letter code, or none with an amount |
//! | `payload_too_large` | 413 | request body over the limit |
//! | `original_missing` | 410 | the document exists but its original file is not in the store |
//! | `internal` | 500 | anything else; details only go to the log |
//!
//! The four rule codes come from [`Rejection::code`]; the rules are in
//! [`crate::validation`].
//!
//! `original_missing` is 410 Gone rather than 404 so that clients can tell
//! "no such document" from "the document's file is lost" by status alone.
//! Its message never contains store paths.

use axum::Json;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::http::error::ApiError;
use crate::http::upload_form::FormError;
use crate::ingest::IngestError;
use crate::listing::ListError;
use crate::records::RecordsError;
use crate::validation::{Code, Rejection};

#[derive(Debug)]
pub enum V1Error {
    Unauthorized,
    Forbidden(String),
    NotFound(String),
    MethodNotAllowed,
    /// A client error; the status is 400 unless axum picked a more precise
    /// 4xx (e.g. 415 for a missing JSON content type).
    InvalidRequest(StatusCode, String),
    /// A 400 with a typed code: a broken rule ([`Rejection::code`]) or
    /// another invalid record.
    Rejected(Code, String),
    PayloadTooLarge(String),
    OriginalMissing(i64),
    /// Logged in full; the client sees a generic message.
    Internal(String),
}

impl V1Error {
    pub fn invalid(message: impl Into<String>) -> Self {
        V1Error::InvalidRequest(StatusCode::BAD_REQUEST, message.into())
    }

    pub fn document_not_found(id: i64) -> Self {
        V1Error::NotFound(format!("document {id} not found"))
    }

    pub fn internal(detail: impl std::fmt::Display) -> Self {
        V1Error::Internal(detail.to_string())
    }
}

#[derive(Serialize)]
struct Body<'a> {
    error: Detail<'a>,
}

#[derive(Serialize)]
struct Detail<'a> {
    code: &'a str,
    message: &'a str,
}

impl IntoResponse for V1Error {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            V1Error::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing or invalid bearer token".to_owned(),
            ),
            V1Error::Forbidden(message) => (StatusCode::FORBIDDEN, "forbidden", message),
            V1Error::NotFound(message) => (StatusCode::NOT_FOUND, "not_found", message),
            V1Error::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "this endpoint does not support the method".to_owned(),
            ),
            V1Error::InvalidRequest(status, message) => (status, "invalid_request", message),
            V1Error::Rejected(code, message) => (StatusCode::BAD_REQUEST, code.as_str(), message),
            V1Error::PayloadTooLarge(message) => {
                (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", message)
            }
            V1Error::OriginalMissing(id) => (
                StatusCode::GONE,
                "original_missing",
                format!("the original file of document {id} is missing from the store"),
            ),
            V1Error::Internal(detail) => {
                tracing::error!("API request failed: {detail}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "internal error".to_owned(),
                )
            }
        };
        let body = Json(Body {
            error: Detail {
                code,
                message: &message,
            },
        });
        let mut response = (status, body).into_response();
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                header::HeaderValue::from_static("Bearer"),
            );
        }
        response
    }
}

/// Errors of the shared extractors (bearer-token auth) in the v1 shape.
impl From<ApiError> for V1Error {
    fn from(e: ApiError) -> Self {
        match e {
            ApiError::Unauthorized => V1Error::Unauthorized,
            ApiError::Forbidden(message) => V1Error::Forbidden(message),
            ApiError::NotFound => V1Error::NotFound("not found".into()),
            ApiError::BadRequest(message) => V1Error::invalid(message),
            ApiError::Status(StatusCode::PAYLOAD_TOO_LARGE, message) => {
                V1Error::PayloadTooLarge(message)
            }
            ApiError::Status(status, message) if status.is_client_error() => {
                V1Error::InvalidRequest(status, message)
            }
            ApiError::Status(status, message) => V1Error::Internal(format!("{status}: {message}")),
            ApiError::Internal(detail) => V1Error::Internal(detail),
        }
    }
}

/// A rejected upload form (bad field, too large).
impl From<FormError> for V1Error {
    fn from(e: FormError) -> Self {
        ApiError::Status(e.status, e.message).into()
    }
}

impl From<IngestError> for V1Error {
    fn from(e: IngestError) -> Self {
        match e {
            IngestError::Rejected(rejection) => rejection.into(),
            other => V1Error::internal(other),
        }
    }
}

impl From<Rejection> for V1Error {
    fn from(rejection: Rejection) -> Self {
        V1Error::Rejected(rejection.code(), rejection.to_string())
    }
}

impl From<RecordsError> for V1Error {
    fn from(e: RecordsError) -> Self {
        match (e.code(), e) {
            (_, RecordsError::Database(e)) => e.into(),
            (Some(code), e) => V1Error::Rejected(code, e.to_string()),
            (None, e) => V1Error::internal(e),
        }
    }
}

impl From<sqlx::Error> for V1Error {
    fn from(e: sqlx::Error) -> Self {
        V1Error::Internal(format!("database: {e}"))
    }
}

impl From<ListError> for V1Error {
    fn from(e: ListError) -> Self {
        match e {
            ListError::Invalid(message) => V1Error::invalid(message),
            ListError::Database(e) => e.into(),
        }
    }
}

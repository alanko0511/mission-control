//! Extractors for `/api/v1` whose rejections use the v1 error shape.

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use super::error::V1Error;
use crate::http::AppState;
use crate::http::auth::{Authenticated, Authorized, ReadAccess, WriteAccess};
use crate::tokens::Bot;

/// A bot with any valid token, whatever its scopes (401 otherwise).
pub struct AnyToken(pub Bot);

impl FromRequestParts<AppState> for AnyToken {
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, V1Error> {
        let Authenticated(bot) = Authenticated::from_request_parts(parts, state).await?;
        Ok(AnyToken(bot))
    }
}

/// A bot whose token has the `read` scope (401 / 403 otherwise).
pub struct Read;

impl FromRequestParts<AppState> for Read {
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, V1Error> {
        ReadAccess::from_request_parts(parts, state).await?;
        Ok(Read)
    }
}

/// A bot whose token has the `write` scope (401 / 403 otherwise).
pub struct Write(pub Bot);

impl FromRequestParts<AppState> for Write {
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, V1Error> {
        let Authorized(bot) = WriteAccess::from_request_parts(parts, state).await?;
        Ok(Write(bot))
    }
}

/// Path parameters; a malformed value is `invalid_request`.
pub struct Path<T>(pub T);

impl<T, S> FromRequestParts<S> for Path<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, V1Error> {
        axum::extract::Path::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Path(value)| Path(value))
            .map_err(|e: PathRejection| V1Error::InvalidRequest(e.status(), e.body_text()))
    }
}

/// Query-string parameters; unknown or malformed ones are `invalid_request`.
pub struct Query<T>(pub T);

impl<T, S> FromRequestParts<S> for Query<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, V1Error> {
        axum::extract::Query::<T>::from_request_parts(parts, state)
            .await
            .map(|axum::extract::Query(value)| Query(value))
            .map_err(|e: QueryRejection| V1Error::InvalidRequest(e.status(), e.body_text()))
    }
}

/// A JSON body. Malformed JSON or a value of the wrong shape (including
/// unknown fields) is a 400 `invalid_request`; other rejections keep
/// their status (e.g. 415 without a JSON content type).
pub struct Json<T>(pub T);

impl<T, S> FromRequest<S> for Json<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = V1Error;

    async fn from_request(request: Request, state: &S) -> Result<Self, V1Error> {
        axum::Json::<T>::from_request(request, state)
            .await
            .map(|axum::Json(value)| Json(value))
            .map_err(|rejection| match rejection {
                JsonRejection::JsonDataError(_) | JsonRejection::JsonSyntaxError(_) => {
                    V1Error::InvalidRequest(
                        StatusCode::BAD_REQUEST,
                        format!("invalid JSON body: {}", rejection.body_text()),
                    )
                }
                other => V1Error::InvalidRequest(other.status(), other.body_text()),
            })
    }
}

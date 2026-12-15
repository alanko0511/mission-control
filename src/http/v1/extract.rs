//! Extractors for `/api/v1` whose rejections use the v1 error shape.

use axum::extract::{FromRequestParts, rejection::PathRejection, rejection::QueryRejection};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use super::error::V1Error;
use crate::http::AppState;
use crate::http::auth::{Authorized, ReadAccess, WriteAccess};
use crate::tokens::Bot;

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

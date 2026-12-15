//! Bearer-token authentication for the bot endpoints (`/api` and
//! `/api/v1`).
//!
//! Handlers take [`ReadAccess`] or [`WriteAccess`] as an extractor: a
//! missing or unknown token is rejected with 401, a valid token without
//! the scope with 403. [`Authenticated`] takes any valid token.

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use sqlx::PgPool;

use super::AppState;
use super::error::ApiError;
use crate::tokens::{self, Bot, Scope};

/// Resolve the `Authorization: Bearer <token>` header to a bot.
async fn authenticate(db: &PgPool, headers: &HeaderMap) -> Result<Bot, ApiError> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, token) = value.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
        })
        .ok_or(ApiError::Unauthorized)?;
    tokens::verify(db, token)
        .await?
        .ok_or(ApiError::Unauthorized)
}

/// A bot whose token has the `read` scope (`WRITE = false`) or the `write`
/// scope (`WRITE = true`).
#[derive(Debug, Clone)]
pub struct Authorized<const WRITE: bool>(pub Bot);

pub type ReadAccess = Authorized<false>;
pub type WriteAccess = Authorized<true>;

impl<const WRITE: bool> FromRequestParts<AppState> for Authorized<WRITE> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let bot = authenticate(&state.db, &parts.headers).await?;
        let scope = if WRITE { Scope::Write } else { Scope::Read };
        if !bot.has(scope) {
            return Err(ApiError::Forbidden(format!(
                "token lacks the {} scope",
                scope.as_str()
            )));
        }
        Ok(Self(bot))
    }
}

/// A bot with any valid token, whatever its scopes (401 otherwise).
#[derive(Debug, Clone)]
pub struct Authenticated(pub Bot);

impl FromRequestParts<AppState> for Authenticated {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        authenticate(&state.db, &parts.headers).await.map(Self)
    }
}

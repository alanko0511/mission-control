//! Shared pieces of the read-only list and report endpoints under
//! `/api/v1`: paging limits, parameter errors and exact money formatting.
//!
//! These endpoints replace raw SQL for bots, so their SQL is fixed: every
//! value a caller sends is a bind parameter, and the only fragments put
//! together at run time are constants chosen by a validated enum (sort
//! orders) or by this module (`money`).

use chrono::NaiveDate;
use serde::Serialize;

/// Rows per page when the caller gives no `limit`.
pub const DEFAULT_LIMIT: i64 = 50;
/// Largest `limit` accepted; a larger one is rejected, not clamped, so a
/// caller never mistakes a short page for the whole result.
pub const MAX_LIMIT: i64 = 500;

/// Which slice of a list to return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Page {
    pub limit: i64,
    pub offset: i64,
}

impl Page {
    /// `limit` 1 to [`MAX_LIMIT`] (default [`DEFAULT_LIMIT`]), `offset` 0 or more.
    pub fn new(limit: Option<i64>, offset: Option<i64>) -> Result<Self, ListError> {
        let limit = check_limit(limit, DEFAULT_LIMIT)?;
        let offset = offset.unwrap_or(0);
        if offset < 0 {
            return Err(ListError::Invalid(format!(
                "offset must not be negative (got {offset})"
            )));
        }
        Ok(Self { limit, offset })
    }
}

/// `limit` (default `default`) if it is 1 to [`MAX_LIMIT`].
pub fn check_limit(limit: Option<i64>, default: i64) -> Result<i64, ListError> {
    let limit = limit.unwrap_or(default);
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(limit)
    } else {
        Err(ListError::Invalid(format!(
            "limit must be between 1 and {MAX_LIMIT} (got {limit})"
        )))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ListError {
    /// A parameter is unusable; the message is meant for the caller.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// SQL rendering `numeric` `expr` as text with at least two decimals and
/// no trailing zeros beyond them: 80 -> "80.00", 1.2345 -> "1.2345".
/// `expr` must be a constant SQL expression, never caller input.
pub(crate) fn money(expr: &str) -> String {
    format!(
        "CASE WHEN scale(trim_scale({expr})) <= 2 THEN round({expr}, 2) \
         ELSE trim_scale({expr}) END::text"
    )
}

/// A text filter, trimmed; blank means no filter.
pub(crate) fn text(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

/// A `LIKE`/`ILIKE` pattern matching any text that contains `value`:
/// `%`, `_` and the escape character `\` in `value` match only
/// themselves. Use it with an explicit `ESCAPE '\'`.
pub(crate) fn contains_pattern(value: &str) -> String {
    let mut pattern = String::with_capacity(value.len() + 2);
    pattern.push('%');
    for c in value.chars() {
        if matches!(c, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern.push('%');
    pattern
}

/// Rejects a date range whose `from` is after its `to`.
pub(crate) fn check_range(from: Option<NaiveDate>, to: Option<NaiveDate>) -> Result<(), ListError> {
    match (from, to) {
        (Some(from), Some(to)) if from > to => {
            Err(ListError::Invalid(format!("from {from} is after to {to}")))
        }
        _ => Ok(()),
    }
}

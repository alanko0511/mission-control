//! Read-only SQL for bots (the MCP `query` tool).
//!
//! The statement runs inside a `READ ONLY` transaction that is always
//! rolled back, with a `statement_timeout`, wrapped as a subquery so that
//! only a single `SELECT`-like statement can run, and with a row cap.
//! Each row comes back as a JSON object in column order.

use std::time::Duration;

use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

type Row = serde_json::Map<String, serde_json::Value>;

/// Limits and privileges for bot queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    pub timeout: Duration,
    pub max_rows: usize,
    /// Rows stop once their JSON would exceed this many bytes.
    pub max_bytes: usize,
    /// Postgres role to run as (`SET LOCAL ROLE`), e.g. one with only
    /// SELECT grants. The connecting role must be a member of it.
    pub role: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct QueryResult {
    pub rows: Vec<Row>,
    pub row_count: usize,
    /// True if more rows matched than were returned.
    pub truncated: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// The statement is not allowed or Postgres refused it (syntax error,
    /// write attempt, timeout, ...). The message is meant for the caller.
    #[error("{0}")]
    Rejected(String),
    #[error(transparent)]
    Database(sqlx::Error),
}

impl From<sqlx::Error> for QueryError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::Database(db) => QueryError::Rejected(db.message().to_owned()),
            other => QueryError::Database(other),
        }
    }
}

/// Run one read-only statement.
pub async fn run(pool: &PgPool, sql: &str, sandbox: &Sandbox) -> Result<QueryResult, QueryError> {
    let sql = single_statement(sql)?;
    execute(pool, sql, &[], sandbox).await
}

/// A named, parameterized query. Amounts come back as exact decimal strings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(tag = "name", rename_all = "snake_case", deny_unknown_fields)]
pub enum Preset {
    /// Money out (negative transaction amounts) per counterparty and
    /// currency between `from` and `to` (inclusive), largest first.
    SpendingByCounterparty { from: NaiveDate, to: NaiveDate },
    /// Sum and count of one record kind per month and currency.
    MonthlyTotals {
        #[serde(default = "default_kind")]
        kind: String,
        from: NaiveDate,
        to: NaiveDate,
    },
    /// The latest balance record per account and currency on or before
    /// `as_of` (default: today).
    LatestBalances {
        #[serde(default)]
        as_of: Option<NaiveDate>,
    },
}

fn default_kind() -> String {
    "transaction".to_owned()
}

/// `numeric` as text with at least two decimals and no trailing zeros
/// beyond them: 80 -> "80.00", 1.2345 -> "1.2345".
fn money(expr: &str) -> String {
    format!(
        "CASE WHEN scale(trim_scale({expr})) <= 2 THEN round({expr}, 2) \
         ELSE trim_scale({expr}) END::text"
    )
}

/// Run a preset.
pub async fn preset(
    pool: &PgPool,
    preset: &Preset,
    sandbox: &Sandbox,
) -> Result<QueryResult, QueryError> {
    let date = |d: &NaiveDate| Some(d.to_string());
    let (sql, binds) = match preset {
        Preset::SpendingByCounterparty { from, to } => (
            format!(
                "SELECT counterparty, currency, {} AS spent, count(*) AS transactions
                 FROM records
                 WHERE kind = 'transaction' AND amount < 0
                   AND occurred_on BETWEEN $1::date AND $2::date
                 GROUP BY counterparty, currency
                 ORDER BY sum(amount), counterparty, currency",
                money("(-sum(amount))")
            ),
            vec![date(from), date(to)],
        ),
        Preset::MonthlyTotals { kind, from, to } => (
            format!(
                "SELECT to_char(occurred_on, 'YYYY-MM') AS month, currency,
                        {} AS total, count(*) AS records
                 FROM records
                 WHERE kind = $1 AND amount IS NOT NULL
                   AND occurred_on BETWEEN $2::date AND $3::date
                 GROUP BY 1, currency
                 ORDER BY 1, currency",
                money("sum(amount)")
            ),
            vec![Some(kind.clone()), date(from), date(to)],
        ),
        Preset::LatestBalances { as_of } => (
            format!(
                "SELECT account, occurred_on, {} AS amount, currency
                 FROM (SELECT DISTINCT ON (r.account_id, r.currency)
                              a.institution || ' / ' || a.name AS account,
                              to_char(r.occurred_on, 'YYYY-MM-DD') AS occurred_on,
                              r.amount, r.currency
                       FROM records r LEFT JOIN accounts a ON a.id = r.account_id
                       WHERE r.kind = 'balance' AND r.amount IS NOT NULL
                         AND r.occurred_on <= coalesce($1::date, current_date)
                       ORDER BY r.account_id, r.currency, r.occurred_on DESC, r.id DESC) latest
                 ORDER BY account, currency",
                money("amount")
            ),
            vec![as_of.as_ref().and_then(date)],
        ),
    };
    execute(pool, &sql, &binds, sandbox).await
}

/// Run `sql` (one statement) read-only with text `binds` for `$1..`.
async fn execute(
    pool: &PgPool,
    sql: &str,
    binds: &[Option<String>],
    sandbox: &Sandbox,
) -> Result<QueryResult, QueryError> {
    // The newline keeps a trailing `-- comment` from swallowing the wrapper.
    let wrapped = format!(
        "SELECT row_to_json(q)::text FROM (\n{sql}\n) AS q LIMIT {}",
        sandbox.max_rows + 1
    );
    let mut tx = pool.begin_with("BEGIN READ ONLY").await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SET LOCAL statement_timeout = {}",
        sandbox.timeout.as_millis()
    )))
    .execute(&mut *tx)
    .await?;
    if let Some(role) = &sandbox.role {
        let quoted = role.replace('"', "\"\"");
        sqlx::query(sqlx::AssertSqlSafe(format!("SET LOCAL ROLE \"{quoted}\"")))
            .execute(&mut *tx)
            .await?;
    }
    let mut statement = sqlx::query_scalar(sqlx::AssertSqlSafe(wrapped)).persistent(false);
    for bind in binds {
        statement = statement.bind(bind);
    }
    let texts: Vec<String> = statement.fetch_all(&mut *tx).await?;
    tx.rollback().await?;

    let mut truncated = texts.len() > sandbox.max_rows;
    let mut rows = Vec::new();
    let mut bytes = 0;
    for text in texts.iter().take(sandbox.max_rows) {
        bytes += text.len();
        if bytes > sandbox.max_bytes {
            truncated = true;
            break;
        }
        let row: Row = serde_json::from_str(text)
            .map_err(|e| QueryError::Rejected(format!("unreadable row: {e}")))?;
        rows.push(row);
    }
    Ok(QueryResult {
        row_count: rows.len(),
        rows,
        truncated,
    })
}

const ALLOWED_KEYWORDS: [&str; 4] = ["select", "with", "values", "table"];

/// The statement without trailing semicolons, if `sql` is one statement
/// that starts with an allowed keyword. This only gives clear errors: the
/// read-only transaction and the subquery wrapper are what enforce it.
fn single_statement(sql: &str) -> Result<&str, QueryError> {
    let tokens = scan(sql);
    let Some(last) = tokens.iter().rposition(|t| *t != Token::Semicolon) else {
        return Err(QueryError::Rejected("the query is empty".into()));
    };
    if tokens[..last].contains(&Token::Semicolon) {
        return Err(QueryError::Rejected("only one statement is allowed".into()));
    }
    let allowed = tokens.iter().find(|t| **t != Token::Paren).is_some_and(|t| {
        matches!(t, Token::Word(word) if ALLOWED_KEYWORDS.iter().any(|k| word.eq_ignore_ascii_case(k)))
    });
    if !allowed {
        return Err(QueryError::Rejected(
            "only read-only SELECT, WITH, VALUES or TABLE statements are allowed".into(),
        ));
    }
    // Cut after the last non-semicolon token.
    Ok(sql[..end_of_last_token(sql)].trim())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    Semicolon,
    Paren,
    Word(&'a str),
    Other,
}

/// Tokens of `sql` that matter for [`single_statement`]: semicolons,
/// opening parentheses and bare words. Quoted strings, quoted identifiers,
/// dollar-quoted bodies and comments are skipped.
fn scan(sql: &str) -> Vec<Token<'_>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &sql[i..];
        match bytes[i] {
            b';' => {
                tokens.push(Token::Semicolon);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::Paren);
                i += 1;
            }
            b'\'' | b'"' => {
                i = skip_quoted(bytes, i);
                tokens.push(Token::Other);
            }
            b'-' if rest.starts_with("--") => {
                i = rest.find('\n').map_or(bytes.len(), |n| i + n + 1);
            }
            b'/' if rest.starts_with("/*") => {
                i = rest.find("*/").map_or(bytes.len(), |n| i + n + 2);
            }
            b'$' => match dollar_tag(rest) {
                Some(tag) => {
                    let body = &rest[tag.len()..];
                    i = body
                        .find(tag)
                        .map_or(bytes.len(), |n| i + tag.len() + n + tag.len());
                    tokens.push(Token::Other);
                }
                None => i += 1,
            },
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let len = rest
                    .bytes()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$')
                    .count();
                tokens.push(Token::Word(&rest[..len]));
                i += len;
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                tokens.push(Token::Other);
                i += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
    }
    tokens
}

/// Index just past a `'...'` or `"..."` starting at `start` (doubled
/// quotes are escapes).
fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// `$tag$` or `$$` at the start of `rest`.
fn dollar_tag(rest: &str) -> Option<&str> {
    let end = rest[1..].find('$')? + 2;
    let tag = &rest[..end];
    tag[1..end - 1]
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        .then_some(tag)
}

/// Byte offset after the statement once trailing semicolons, whitespace and
/// comments are removed.
fn end_of_last_token(sql: &str) -> usize {
    let mut end = sql.len();
    loop {
        let trimmed = sql[..end].trim_end();
        if let Some(stripped) = trimmed.strip_suffix(';') {
            end = stripped.len();
        } else {
            return trimmed.len();
        }
    }
}

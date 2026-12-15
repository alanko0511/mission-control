//! Read-only reports over records (`/api/v1/reports/*`): the semantics of
//! the `crate::query` presets (spending by counterparty, monthly totals,
//! latest balances) with fixed, parameterized SQL.
//!
//! Amounts are exact decimal strings with at least two decimals
//! ([`money`]). Sums never mix currencies: every total is per currency.
//! "Today" is Postgres's `current_date`, as in the presets.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::listing::{ListError, Page, check_range, money};
use crate::records;

/// Query parameters of `GET /api/v1/reports/spending`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpendingParams {
    /// First day, YYYY-MM-DD (default: the first day of `to`'s month).
    #[serde(default)]
    pub from: Option<NaiveDate>,
    /// Last day, YYYY-MM-DD, inclusive (default: today).
    #[serde(default)]
    pub to: Option<NaiveDate>,
    /// Counterparty rows, 1 to [`crate::listing::MAX_LIMIT`] (default 50).
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CounterpartySpending {
    /// `null` groups spending without a counterparty.
    pub counterparty: Option<String>,
    pub currency: Option<String>,
    /// Money out, as a positive decimal.
    pub total: String,
    /// Transactions summed.
    pub count: i64,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct CurrencyTotal {
    pub currency: Option<String>,
    pub total: String,
    pub count: i64,
}

#[derive(Debug, Serialize)]
pub struct Spending {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// Largest total first, at most `limit` rows.
    pub counterparties: Vec<CounterpartySpending>,
    /// Counterparty rows returned.
    pub count: usize,
    pub limit: i64,
    /// Grand total per currency over all counterparties (not only those
    /// returned), by currency.
    pub totals: Vec<CurrencyTotal>,
}

/// Spending: `transaction` records with a negative amount, between `from`
/// and `to` (inclusive), per counterparty and currency.
pub async fn spending(pool: &PgPool, params: SpendingParams) -> Result<Spending, ListError> {
    let page = Page::new(params.limit, None)?;
    let (from, to): (NaiveDate, NaiveDate) = sqlx::query_as(
        "SELECT coalesce($1::date, date_trunc('month', coalesce($2::date, current_date))::date),
                coalesce($2::date, current_date)",
    )
    .bind(params.from)
    .bind(params.to)
    .fetch_one(pool)
    .await?;
    check_range(Some(from), Some(to))?;

    const SPENT: &str = "kind = 'transaction' AND amount < 0
                         AND occurred_on BETWEEN $1::date AND $2::date";
    let counterparties: Vec<CounterpartySpending> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT counterparty, currency, {total} AS total, count(*) AS count
         FROM records WHERE {SPENT}
         GROUP BY counterparty, currency
         ORDER BY sum(amount), counterparty, currency
         LIMIT $3",
        total = money("(-sum(amount))"),
    )))
    .bind(from)
    .bind(to)
    .bind(page.limit)
    .fetch_all(pool)
    .await?;
    let totals = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT currency, {total} AS total, count(*) AS count
         FROM records WHERE {SPENT}
         GROUP BY currency
         ORDER BY currency",
        total = money("(-sum(amount))"),
    )))
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await?;
    Ok(Spending {
        from,
        to,
        count: counterparties.len(),
        counterparties,
        limit: page.limit,
        totals,
    })
}

/// Query parameters of `GET /api/v1/reports/monthly`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonthlyParams {
    /// Record kind to sum (default "transaction").
    #[serde(default)]
    pub kind: Option<String>,
    /// First day, YYYY-MM-DD (default: the first day of the month eleven
    /// months before `to`'s, so twelve months in all).
    #[serde(default)]
    pub from: Option<NaiveDate>,
    /// Last day, YYYY-MM-DD, inclusive (default: today).
    #[serde(default)]
    pub to: Option<NaiveDate>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct MonthTotal {
    /// YYYY-MM.
    pub month: String,
    pub currency: Option<String>,
    /// Signed sum of the amounts (money out is negative).
    pub total: String,
    pub count: i64,
}

#[derive(Debug, Serialize)]
pub struct Monthly {
    pub kind: String,
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// By month, then currency; months without records are left out.
    pub months: Vec<MonthTotal>,
}

/// Sum and count of one kind's amounts per month and currency (records
/// without an amount are left out).
pub async fn monthly(pool: &PgPool, params: MonthlyParams) -> Result<Monthly, ListError> {
    let kind = records::kind(params.kind)?.unwrap_or_else(|| "transaction".to_owned());
    let (from, to): (NaiveDate, NaiveDate) = sqlx::query_as(
        "SELECT coalesce($1::date, (date_trunc('month', coalesce($2::date, current_date))
                                    - interval '11 months')::date),
                coalesce($2::date, current_date)",
    )
    .bind(params.from)
    .bind(params.to)
    .fetch_one(pool)
    .await?;
    check_range(Some(from), Some(to))?;
    let months = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT to_char(occurred_on, 'YYYY-MM') AS month, currency,
                {total} AS total, count(*) AS count
         FROM records
         WHERE kind = $1 AND amount IS NOT NULL
           AND occurred_on BETWEEN $2::date AND $3::date
         GROUP BY 1, currency
         ORDER BY 1, currency",
        total = money("sum(amount)"),
    )))
    .bind(&kind)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await?;
    Ok(Monthly {
        kind,
        from,
        to,
        months,
    })
}

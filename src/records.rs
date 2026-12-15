//! Structured records (transactions, balances, bills, usage, orders, tax
//! room): idempotent batch upsert keyed by `source + external_id`, used by
//! `POST /api/v1/records` (via `crate::operations::add_records`).
//!
//! A batch is all-or-nothing: every record is validated first, then all are
//! written in one transaction, then indexed. Re-sending a record with the
//! same values changes nothing (`unchanged`); different values update it in
//! place (`updated`).
//!
//! Also the read side for `/api/v1`: [`list`] (filtered, sorted, paged
//! records with exact decimal amounts) and [`accounts`].

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::listing::{ListError, Page, check_range, money, text};
use crate::search::{self, SearchIndex};
use crate::validation::{
    self, AmountError, Code, CurrencyError, MissingAmount, Rejection, is_decimal,
};

/// Most records accepted in one call.
pub const MAX_BATCH: usize = 1000;

pub const KINDS: [&str; 6] = [
    "transaction",
    "balance",
    "bill",
    "usage",
    "order",
    "tax_room",
];

/// Kinds that are about money: they need an amount and a currency.
/// `usage` (e.g. kWh) does not.
pub const MONEY_KINDS: [&str; 5] = ["transaction", "balance", "bill", "order", "tax_room"];

/// One record as supplied by a bot.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRecord {
    /// transaction, balance, bill, usage, order or tax_room.
    pub kind: String,
    /// Producer of the record; defaults to the calling bot's name.
    #[serde(default)]
    pub source: Option<String>,
    /// Stable id within `source`; re-sending it updates the record.
    pub external_id: String,
    /// The date the record is about (YYYY-MM-DD).
    pub occurred_on: NaiveDate,
    /// Optional period covered (billing or usage period), YYYY-MM-DD.
    #[serde(default)]
    pub period_start: Option<NaiveDate>,
    #[serde(default)]
    pub period_end: Option<NaiveDate>,
    /// Decimal amount as a string ("-12.50") or number; negative is money out.
    #[serde(default)]
    pub amount: Option<Decimal>,
    /// ISO 4217 code, required with `amount`.
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub counterparty: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// The account this record belongs to; created on first use.
    #[serde(default)]
    pub account: Option<AccountRef>,
    /// Id of a stored document this record comes from (e.g. the statement).
    #[serde(default)]
    pub document_id: Option<i64>,
    /// Anything else, as a JSON object (e.g. `{"kwh": "412.5"}`).
    #[serde(default)]
    pub data: serde_json::Map<String, serde_json::Value>,
}

/// An account, identified by institution and account name.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRef {
    /// Bank, card issuer, utility or shop, e.g. "Example Bank".
    pub institution: String,
    /// The account's name at that institution, e.g. "Chequing".
    pub name: String,
}

/// A decimal given as a JSON string or number.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Decimal {
    Text(String),
    Number(serde_json::Number),
}

impl Decimal {
    fn as_string(&self) -> String {
        match self {
            Decimal::Text(text) => text.trim().to_owned(),
            Decimal::Number(number) => number.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inserted,
    Updated,
    /// Already stored with identical values.
    Unchanged,
}

/// The outcome for one submitted record, in submission order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Upserted {
    pub id: i64,
    pub source: String,
    pub external_id: String,
    pub status: Status,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordsError {
    /// The batch or a record is unusable (`invalid_request`); for a record
    /// the message starts with `records[<index>]`.
    #[error("{0}")]
    Invalid(String),
    /// A record breaks a rule with its own code ([`Rejection::code`]).
    #[error("records[{index}]: {rejection}")]
    Rejected { index: usize, rejection: Rejection },
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl RecordsError {
    /// The `/api/v1` error code of a client error; `None` for a database
    /// failure.
    pub fn code(&self) -> Option<Code> {
        match self {
            RecordsError::Invalid(_) => Some(Code::InvalidRequest),
            RecordsError::Rejected { rejection, .. } => Some(rejection.code()),
            RecordsError::Database(_) => None,
        }
    }
}

/// Why one record is unusable.
enum Problem {
    Invalid(String),
    Rejected(Rejection),
}

impl From<String> for Problem {
    fn from(message: String) -> Self {
        Problem::Invalid(message)
    }
}

impl From<&str> for Problem {
    fn from(message: &str) -> Self {
        Problem::Invalid(message.to_owned())
    }
}

/// A record after validation and normalization.
struct Valid {
    kind: String,
    source: String,
    external_id: String,
    occurred_on: NaiveDate,
    period_start: Option<NaiveDate>,
    period_end: Option<NaiveDate>,
    amount: Option<String>,
    currency: Option<String>,
    counterparty: Option<String>,
    description: Option<String>,
    account: Option<AccountRef>,
    document_id: Option<i64>,
    data: serde_json::Map<String, serde_json::Value>,
}

fn validate(record: NewRecord, default_source: &str) -> Result<Valid, Problem> {
    let text = |value: Option<String>| value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let kind = record.kind.trim().to_owned();
    if !KINDS.contains(&kind.as_str()) {
        return Err(format!("kind {kind:?} is not one of {}", KINDS.join(", ")).into());
    }
    let source = match record.source {
        None => default_source.trim().to_owned(),
        Some(source) => source.trim().to_owned(),
    };
    if source.is_empty() {
        return Err("source must not be empty".into());
    }
    let external_id = record.external_id.trim().to_owned();
    if external_id.is_empty() {
        return Err("external_id must not be empty".into());
    }
    let amount = record.amount.as_ref().map(Decimal::as_string);
    if let Some(amount) = &amount {
        validation::check_amount(amount)
            .map_err(|e: AmountError| Problem::Rejected(Rejection::InvalidAmount(e)))?;
    } else if MONEY_KINDS.contains(&kind.as_str()) {
        return Err(Problem::Rejected(Rejection::AmountsRequired(
            MissingAmount::Record(kind),
        )));
    }
    let currency = match text(record.currency) {
        None => None,
        Some(raw) => Some(validation::currency_code(&raw).ok_or_else(|| {
            Problem::Rejected(Rejection::InvalidCurrency(CurrencyError::NotIso(
                raw.to_ascii_uppercase(),
            )))
        })?),
    };
    if amount.is_some() && currency.is_none() {
        return Err(Problem::Rejected(Rejection::InvalidCurrency(
            CurrencyError::Missing,
        )));
    }
    if let (Some(start), Some(end)) = (record.period_start, record.period_end)
        && start > end
    {
        return Err("period_start is after period_end".into());
    }
    let account = match record.account {
        None => None,
        Some(account) => {
            let (institution, name) = (account.institution.trim(), account.name.trim());
            if institution.is_empty() || name.is_empty() {
                return Err("account needs a non-empty institution and name".into());
            }
            Some(AccountRef {
                institution: institution.to_owned(),
                name: name.to_owned(),
            })
        }
    };
    Ok(Valid {
        kind,
        source,
        external_id,
        occurred_on: record.occurred_on,
        period_start: record.period_start,
        period_end: record.period_end,
        amount,
        currency,
        counterparty: text(record.counterparty),
        description: text(record.description),
        account,
        document_id: record.document_id,
        data: record.data,
    })
}

/// Upsert `records`; `default_source` applies where a record has none.
/// Indexing failures are logged only (`reindex` repairs the index).
pub async fn upsert(
    pool: &PgPool,
    index: &dyn SearchIndex,
    default_source: &str,
    records: Vec<NewRecord>,
) -> Result<Vec<Upserted>, RecordsError> {
    if records.len() > MAX_BATCH {
        return Err(RecordsError::Invalid(format!(
            "send at most {MAX_BATCH} records per call (got {})",
            records.len()
        )));
    }
    let valid = records
        .into_iter()
        .enumerate()
        .map(|(index, record)| {
            validate(record, default_source).map_err(|problem| match problem {
                Problem::Invalid(reason) => {
                    RecordsError::Invalid(format!("records[{index}]: {reason}"))
                }
                Problem::Rejected(rejection) => RecordsError::Rejected { index, rejection },
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut tx = pool.begin().await?;
    for (i, record) in valid.iter().enumerate() {
        if let Some(id) = record.document_id {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM documents WHERE id = $1)")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            if !exists {
                return Err(RecordsError::Invalid(format!(
                    "records[{i}]: document {id} does not exist"
                )));
            }
        }
    }
    let mut saved = Vec::with_capacity(valid.len());
    for record in valid {
        let account_id = match &record.account {
            Some(account) => Some(account_id(&mut tx, account).await?),
            None => None,
        };
        // Only rows whose values differ are updated, so re-sending a batch
        // leaves `updated_at` alone. `xmax = 0` marks a freshly inserted row.
        let written: Option<(i64, bool)> = sqlx::query_as(
            "INSERT INTO records AS r (kind, source, external_id, occurred_on, period_start,
                                       period_end, amount, currency, counterparty, description,
                                       account_id, document_id, data)
             VALUES ($1, $2, $3, $4, $5, $6, $7::numeric, $8, $9, $10, $11, $12, $13)
             ON CONFLICT (source, external_id) DO UPDATE
             SET kind = EXCLUDED.kind, occurred_on = EXCLUDED.occurred_on,
                 period_start = EXCLUDED.period_start, period_end = EXCLUDED.period_end,
                 amount = EXCLUDED.amount, currency = EXCLUDED.currency,
                 counterparty = EXCLUDED.counterparty, description = EXCLUDED.description,
                 account_id = EXCLUDED.account_id, document_id = EXCLUDED.document_id,
                 data = EXCLUDED.data
             WHERE (r.kind, r.occurred_on, r.period_start, r.period_end, r.amount, r.currency,
                    r.counterparty, r.description, r.account_id, r.document_id, r.data)
                   IS DISTINCT FROM
                   (EXCLUDED.kind, EXCLUDED.occurred_on, EXCLUDED.period_start,
                    EXCLUDED.period_end, EXCLUDED.amount, EXCLUDED.currency,
                    EXCLUDED.counterparty, EXCLUDED.description, EXCLUDED.account_id,
                    EXCLUDED.document_id, EXCLUDED.data)
             RETURNING id, (xmax = 0) AS inserted",
        )
        .bind(&record.kind)
        .bind(&record.source)
        .bind(&record.external_id)
        .bind(record.occurred_on)
        .bind(record.period_start)
        .bind(record.period_end)
        .bind(&record.amount)
        .bind(&record.currency)
        .bind(&record.counterparty)
        .bind(&record.description)
        .bind(account_id)
        .bind(record.document_id)
        .bind(sqlx::types::Json(&record.data))
        .fetch_optional(&mut *tx)
        .await?;
        let (id, status) = match written {
            Some((id, true)) => (id, Status::Inserted),
            Some((id, false)) => (id, Status::Updated),
            None => {
                let id = sqlx::query_scalar(
                    "SELECT id FROM records WHERE source = $1 AND external_id = $2",
                )
                .bind(&record.source)
                .bind(&record.external_id)
                .fetch_one(&mut *tx)
                .await?;
                (id, Status::Unchanged)
            }
        };
        saved.push(Upserted {
            id,
            source: record.source,
            external_id: record.external_id,
            status,
        });
    }
    tx.commit().await?;

    let ids: Vec<i64> = saved.iter().map(|s| s.id).collect();
    if let Err(e) = search::index_records(pool, index, &ids).await {
        tracing::warn!("records stored but not indexed (run reindex): {e}");
    }
    Ok(saved)
}

/// Id of the account, created if it does not exist yet.
async fn account_id(
    tx: &mut sqlx::PgTransaction<'_>,
    account: &AccountRef,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "WITH created AS (
             INSERT INTO accounts (institution, name) VALUES ($1, $2)
             ON CONFLICT (institution, name) DO NOTHING
             RETURNING id)
         SELECT id FROM created
         UNION ALL
         SELECT id FROM accounts WHERE institution = $1 AND name = $2
         LIMIT 1",
    )
    .bind(&account.institution)
    .bind(&account.name)
    .fetch_one(&mut **tx)
    .await
}

/// Records linked to a document, oldest first.
pub async fn for_document(pool: &PgPool, document_id: i64) -> Result<Vec<Record>, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} WHERE r.document_id = $1 ORDER BY r.occurred_on, r.id",
        record_select()
    )))
    .bind(document_id)
    .fetch_all(pool)
    .await
}

/// A stored record as listed by `GET /api/v1/records`. `amount` is the
/// exact decimal as a string ("-12.50"); `account` is "Institution / Name".
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Record {
    pub id: i64,
    pub kind: String,
    pub source: String,
    pub external_id: String,
    pub occurred_on: NaiveDate,
    pub period_start: Option<NaiveDate>,
    pub period_end: Option<NaiveDate>,
    pub amount: Option<String>,
    pub currency: Option<String>,
    pub account_id: Option<i64>,
    pub account: Option<String>,
    pub document_id: Option<i64>,
    pub counterparty: Option<String>,
    pub description: Option<String>,
    pub data: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Query parameters of `GET /api/v1/records`. Every filter is optional;
/// a blank text value is the same as leaving it out.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// One of [`KINDS`].
    #[serde(default)]
    pub kind: Option<String>,
    /// The record's producer, exact.
    #[serde(default)]
    pub source: Option<String>,
    /// Case-insensitive text in the counterparty or description.
    #[serde(default)]
    pub q: Option<String>,
    /// Case-insensitive text in the account label "Institution / Name".
    #[serde(default)]
    pub account: Option<String>,
    /// The account's id (see `GET /api/v1/accounts`).
    #[serde(default)]
    pub account_id: Option<i64>,
    /// Records linked to this document.
    #[serde(default)]
    pub document_id: Option<i64>,
    /// Earliest `occurred_on`, YYYY-MM-DD (inclusive).
    #[serde(default)]
    pub from: Option<NaiveDate>,
    /// Latest `occurred_on`, YYYY-MM-DD (inclusive).
    #[serde(default)]
    pub to: Option<NaiveDate>,
    /// Smallest amount, a decimal like "-12.50" (records without an
    /// amount never match an amount filter).
    #[serde(default)]
    pub min_amount: Option<String>,
    /// Largest amount, a decimal.
    #[serde(default)]
    pub max_amount: Option<String>,
    #[serde(default)]
    pub sort: RecordSort,
    /// 1 to [`crate::listing::MAX_LIMIT`] (default 50).
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

/// Order of `GET /api/v1/records`; ties are broken by id in the same direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordSort {
    /// Newest `occurred_on` first (default).
    #[default]
    DateDesc,
    DateAsc,
    /// Largest amount first; records without an amount last.
    AmountDesc,
    /// Smallest (most negative) amount first; records without an amount last.
    AmountAsc,
}

impl RecordSort {
    fn order_by(self) -> &'static str {
        match self {
            RecordSort::DateDesc => "r.occurred_on DESC, r.id DESC",
            RecordSort::DateAsc => "r.occurred_on ASC, r.id ASC",
            RecordSort::AmountDesc => "r.amount DESC NULLS LAST, r.id DESC",
            RecordSort::AmountAsc => "r.amount ASC NULLS LAST, r.id ASC",
        }
    }
}

/// One page of records.
#[derive(Debug, Serialize)]
pub struct RecordList {
    pub records: Vec<Record>,
    /// Records in this page.
    pub count: usize,
    #[serde(flatten)]
    pub page: Page,
}

/// Records matching `params`, one page.
pub async fn list(pool: &PgPool, params: ListParams) -> Result<RecordList, ListError> {
    let page = Page::new(params.limit, params.offset)?;
    let kind = kind(params.kind)?;
    check_range(params.from, params.to)?;
    let min_amount = decimal("min_amount", params.min_amount)?;
    let max_amount = decimal("max_amount", params.max_amount)?;
    let records: Vec<Record> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{select}
         WHERE ($1::text IS NULL OR r.kind = $1)
           AND ($2::text IS NULL OR r.source = $2)
           AND ($3::bigint IS NULL OR r.document_id = $3)
           AND ($4::date IS NULL OR r.occurred_on >= $4)
           AND ($5::date IS NULL OR r.occurred_on <= $5)
           AND ($6::text IS NULL
                OR strpos(lower(concat_ws(' ', r.counterparty, r.description)), lower($6)) > 0)
           AND ($7::text IS NULL
                OR strpos(lower(a.institution || ' / ' || a.name), lower($7)) > 0)
           AND ($8::bigint IS NULL OR r.account_id = $8)
           AND ($9::numeric IS NULL OR r.amount >= $9::numeric)
           AND ($10::numeric IS NULL OR r.amount <= $10::numeric)
         ORDER BY {order_by}
         LIMIT $11 OFFSET $12",
        select = record_select(),
        order_by = params.sort.order_by(),
    )))
    .bind(kind)
    .bind(text(params.source))
    .bind(params.document_id)
    .bind(params.from)
    .bind(params.to)
    .bind(text(params.q))
    .bind(text(params.account))
    .bind(params.account_id)
    .bind(min_amount)
    .bind(max_amount)
    .bind(page.limit)
    .bind(page.offset)
    .fetch_all(pool)
    .await?;
    Ok(RecordList {
        count: records.len(),
        records,
        page,
    })
}

/// `SELECT ... FROM records r LEFT JOIN accounts a` producing [`Record`] rows.
fn record_select() -> String {
    format!(
        "SELECT r.id, r.kind, r.source, r.external_id, r.occurred_on, r.period_start,
                r.period_end, {amount} AS amount, r.currency, r.account_id,
                a.institution || ' / ' || a.name AS account, r.document_id, r.counterparty,
                r.description, r.data, r.created_at, r.updated_at
         FROM records r LEFT JOIN accounts a ON a.id = r.account_id",
        amount = money("r.amount"),
    )
}

/// The records with these ids, in the order given; ids with no record are
/// left out.
pub async fn by_ids(pool: &PgPool, ids: &[i64]) -> Result<Vec<Record>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{select}
         JOIN unnest($1::bigint[]) WITH ORDINALITY AS wanted(id, position) ON wanted.id = r.id
         ORDER BY wanted.position",
        select = record_select(),
    )))
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// An amount filter: a decimal string like "-12.50", or nothing if blank.
fn decimal(name: &str, value: Option<String>) -> Result<Option<String>, ListError> {
    match text(value) {
        Some(value) if !is_decimal(&value) => Err(ListError::Invalid(format!(
            "{name} {value:?} is not a decimal number like \"-12.50\""
        ))),
        value => Ok(value),
    }
}

/// A kind filter: one of [`KINDS`], or nothing if blank.
pub(crate) fn kind(value: Option<String>) -> Result<Option<String>, ListError> {
    match text(value) {
        Some(kind) if !KINDS.contains(&kind.as_str()) => Err(ListError::Invalid(format!(
            "kind {kind:?} is not one of {}",
            KINDS.join(", ")
        ))),
        kind => Ok(kind),
    }
}

/// An account with a summary of its records (`GET /api/v1/accounts`).
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Account {
    pub id: i64,
    pub institution: String,
    pub name: String,
    /// "Institution / Name", as records show their account.
    pub label: String,
    pub kind: Option<String>,
    pub currency: Option<String>,
    /// The owning person's name.
    pub owner: Option<String>,
    /// Records of this account.
    pub records: i64,
    /// `occurred_on` of its oldest and newest record.
    pub first_record_on: Option<NaiveDate>,
    pub last_record_on: Option<NaiveDate>,
}

/// Query parameters of `GET /api/v1/accounts`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountParams {
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct AccountList {
    pub accounts: Vec<Account>,
    pub count: usize,
    #[serde(flatten)]
    pub page: Page,
}

/// Every account (also those without records), by institution and name.
pub async fn accounts(pool: &PgPool, params: AccountParams) -> Result<AccountList, ListError> {
    let page = Page::new(params.limit, params.offset)?;
    let accounts: Vec<Account> = sqlx::query_as(
        "SELECT a.id, a.institution, a.name, a.institution || ' / ' || a.name AS label,
                a.kind, a.currency, p.name AS owner,
                count(r.id) AS records,
                min(r.occurred_on) AS first_record_on,
                max(r.occurred_on) AS last_record_on
         FROM accounts a
         LEFT JOIN people p ON p.id = a.owner_id
         LEFT JOIN records r ON r.account_id = a.id
         GROUP BY a.id, p.name
         ORDER BY a.institution, a.name, a.id
         LIMIT $1 OFFSET $2",
    )
    .bind(page.limit)
    .bind(page.offset)
    .fetch_all(pool)
    .await?;
    Ok(AccountList {
        count: accounts.len(),
        accounts,
        page,
    })
}

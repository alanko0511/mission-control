//! The rules mission-control applies to new documents and records: the one
//! implementation shared by the server (`src/validation.rs` wraps it in its
//! typed rejections and messages) and by the `mc` client (which checks the
//! same rules before sending anything). The server stays authoritative; mc
//! only fails earlier with the same [`Code`].
//!
//! std only: this crate is a dependency of the light `mc` client.

/// Most digits after the decimal point: `records.amount` is
/// `numeric(19, 4)`, which would silently round a fifth one.
pub const MAX_DECIMAL_PLACES: usize = 4;
/// Most digits before the decimal point (leading zeros not counted):
/// `numeric(19, 4)` leaves 15, and more would overflow the column.
pub const MAX_INTEGER_DIGITS: usize = 15;
/// Longest accepted description, in characters (Unicode scalar values, not
/// bytes). The `documents.description` CHECK constraint uses the same limit.
pub const MAX_DESCRIPTION_CHARS: usize = 2000;

/// Record kinds the server accepts.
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

/// Document types that must carry amounts (matched trimmed, any case).
pub const DOC_TYPES_NEEDING_AN_AMOUNT: [&str; 3] = ["bill", "invoice", "receipt"];
/// The document type that must carry its closing balance.
pub const STATEMENT: &str = "statement";
/// Labels that mark a statement's closing balance, compared in lower
/// case with `_`, `-` and runs of whitespace read as one space.
pub const CLOSING_BALANCE_LABELS: [&str; 3] = ["balance", "closing balance", "closing"];

/// The stable `code` of a rejection in the `/api/v1` error shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    InvalidRequest,
    DescriptionRequired,
    AmountsRequired,
    InvalidAmount,
    InvalidCurrency,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::InvalidRequest => "invalid_request",
            Code::DescriptionRequired => "description_required",
            Code::AmountsRequired => "amounts_required",
            Code::InvalidAmount => "invalid_amount",
            Code::InvalidCurrency => "invalid_currency",
        }
    }
}

/// Why a description is unusable (a missing one is the caller's to report,
/// also as [`Code::DescriptionRequired`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptionProblem {
    Blank,
    /// The trimmed length in characters.
    TooLong(usize),
}

impl DescriptionProblem {
    pub fn code(self) -> Code {
        match self {
            DescriptionProblem::Blank => Code::DescriptionRequired,
            DescriptionProblem::TooLong(_) => Code::InvalidRequest,
        }
    }
}

/// The trimmed description, if it is not blank and at most
/// [`MAX_DESCRIPTION_CHARS`] characters long.
pub fn check_description(raw: &str) -> Result<&str, DescriptionProblem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DescriptionProblem::Blank);
    }
    let chars = trimmed.chars().count();
    if chars > MAX_DESCRIPTION_CHARS {
        return Err(DescriptionProblem::TooLong(chars));
    }
    Ok(trimmed)
}

/// Why an amount is unusable ([`Code::InvalidAmount`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmountProblem {
    /// Not `-?digits(.digits)?`.
    NotDecimal,
    /// More than [`MAX_DECIMAL_PLACES`] digits after the point.
    TooPrecise,
    /// More than [`MAX_INTEGER_DIGITS`] digits before the point.
    TooLarge,
}

/// `-?digits(.digits)?`
pub fn is_decimal(value: &str) -> bool {
    let (whole, fraction) = split_decimal(value);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    digits(whole) && fraction.is_none_or(digits)
}

/// The digits before and after the point, without the sign.
fn split_decimal(value: &str) -> (&str, Option<&str>) {
    let unsigned = value.strip_prefix('-').unwrap_or(value);
    match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    }
}

/// Check a trimmed amount: a decimal number that fits the stored precision
/// exactly (no rounding, no overflow).
pub fn check_amount(value: &str) -> Result<(), AmountProblem> {
    if !is_decimal(value) {
        return Err(AmountProblem::NotDecimal);
    }
    let (whole, fraction) = split_decimal(value);
    if fraction.is_some_and(|f| f.len() > MAX_DECIMAL_PLACES) {
        return Err(AmountProblem::TooPrecise);
    }
    if whole.trim_start_matches('0').len() > MAX_INTEGER_DIGITS {
        return Err(AmountProblem::TooLarge);
    }
    Ok(())
}

/// The ISO 4217 code in `raw` (trimmed, upper-cased), if it is one.
pub fn currency_code(raw: &str) -> Option<String> {
    let code = raw.trim().to_ascii_uppercase();
    (code.len() == 3 && code.bytes().all(|c| c.is_ascii_uppercase())).then_some(code)
}

/// Whether an amount label names a closing balance.
pub fn is_closing_balance(label: Option<&str>) -> bool {
    let Some(label) = label else {
        return false;
    };
    let words = label.to_lowercase().replace(['_', '-'], " ");
    let normalized = words.split_whitespace().collect::<Vec<_>>().join(" ");
    CLOSING_BALANCE_LABELS.contains(&normalized.as_str())
}

/// One amount of a new document, as far as the rules look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentAmount<'a> {
    pub label: Option<&'a str>,
    pub amount: &'a str,
}

/// Why a new document's amounts are not enough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentProblem {
    /// An amount (trimmed) does not fit the stored precision.
    InvalidAmount {
        amount: String,
        problem: AmountProblem,
    },
    /// A bill, invoice or receipt without amounts; `doc_type` is trimmed
    /// and lower-cased.
    AmountRequired { doc_type: String },
    /// A statement without an amount labelled as its closing balance.
    ClosingBalanceRequired,
}

impl DocumentProblem {
    pub fn code(&self) -> Code {
        match self {
            DocumentProblem::InvalidAmount { .. } => Code::InvalidAmount,
            DocumentProblem::AmountRequired { .. } | DocumentProblem::ClosingBalanceRequired => {
                Code::AmountsRequired
            }
        }
    }
}

/// What a new document must carry once its description is checked:
/// amounts that fit the stored precision (in order); at least one amount
/// for a bill, invoice or receipt; a closing balance for a statement.
pub fn check_document_amounts(
    doc_type: Option<&str>,
    amounts: &[DocumentAmount],
) -> Result<(), DocumentProblem> {
    for amount in amounts {
        let value = amount.amount.trim();
        check_amount(value).map_err(|problem| DocumentProblem::InvalidAmount {
            amount: value.to_owned(),
            problem,
        })?;
    }
    let doc_type = doc_type
        .map(|t| t.trim().to_lowercase())
        .unwrap_or_default();
    if DOC_TYPES_NEEDING_AN_AMOUNT.contains(&doc_type.as_str()) && amounts.is_empty() {
        return Err(DocumentProblem::AmountRequired { doc_type });
    }
    if doc_type == STATEMENT && !amounts.iter().any(|a| is_closing_balance(a.label)) {
        return Err(DocumentProblem::ClosingBalanceRequired);
    }
    Ok(())
}

/// Why a record's amount or currency is unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordProblem {
    /// The amount as given (trimmed) does not fit.
    InvalidAmount {
        amount: String,
        problem: AmountProblem,
    },
    /// A kind in [`MONEY_KINDS`] without an amount.
    AmountRequired,
    /// The currency as given (trimmed) is not an ISO 4217 code.
    CurrencyNotIso(String),
    /// An amount without a currency.
    CurrencyMissing,
}

impl RecordProblem {
    pub fn code(&self) -> Code {
        match self {
            RecordProblem::InvalidAmount { .. } => Code::InvalidAmount,
            RecordProblem::AmountRequired => Code::AmountsRequired,
            RecordProblem::CurrencyNotIso(_) | RecordProblem::CurrencyMissing => {
                Code::InvalidCurrency
            }
        }
    }
}

/// Check a record's money fields, in this order: the amount fits (or, for
/// a money kind, is there), the currency is an ISO code, an amount has a
/// currency. `kind` is matched exactly (the server trims it, no case
/// folding); `amount` is the trimmed decimal text and `currency` the
/// trimmed, non-blank value, if given. Returns the normalised currency.
pub fn check_record_money(
    kind: &str,
    amount: Option<&str>,
    currency: Option<&str>,
) -> Result<Option<String>, RecordProblem> {
    match amount {
        Some(amount) => {
            check_amount(amount).map_err(|problem| RecordProblem::InvalidAmount {
                amount: amount.to_owned(),
                problem,
            })?;
        }
        None if MONEY_KINDS.contains(&kind) => return Err(RecordProblem::AmountRequired),
        None => {}
    }
    let currency = match currency {
        None => None,
        Some(raw) => {
            Some(currency_code(raw).ok_or_else(|| RecordProblem::CurrencyNotIso(raw.to_owned()))?)
        }
    };
    if amount.is_some() && currency.is_none() {
        return Err(RecordProblem::CurrencyMissing);
    }
    Ok(currency)
}

//! What the server requires of uploads and records: the rules and their
//! message texts live in `mc_rules` (shared with the `mc` client); this
//! module gives them the server's typed [`Rejection`]s.

use crate::description::{Description, DescriptionError};
use crate::ingest::Metadata;

use mc_rules::{AmountProblem, NewAmount, Problem};
pub use mc_rules::{
    Code, MAX_DECIMAL_PLACES, MAX_INTEGER_DIGITS, currency_code, is_closing_balance, is_decimal,
};

/// Why an amount is unusable; the text is the shared rule's
/// ([`mc_rules::Problem`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmountError {
    NotDecimal(String),
    TooPrecise(String),
    TooLarge(String),
}

impl std::fmt::Display for AmountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (amount, problem) = match self {
            AmountError::NotDecimal(amount) => (amount, AmountProblem::NotDecimal),
            AmountError::TooPrecise(amount) => (amount, AmountProblem::TooPrecise),
            AmountError::TooLarge(amount) => (amount, AmountProblem::TooLarge),
        };
        Problem::InvalidAmount {
            amount: amount.clone(),
            problem,
        }
        .fmt(f)
    }
}

impl std::error::Error for AmountError {}

impl AmountError {
    pub fn new(problem: AmountProblem, value: &str) -> Self {
        let value = value.to_owned();
        match problem {
            AmountProblem::NotDecimal => AmountError::NotDecimal(value),
            AmountProblem::TooPrecise => AmountError::TooPrecise(value),
            AmountProblem::TooLarge => AmountError::TooLarge(value),
        }
    }
}

/// Check a trimmed amount: a decimal number that fits the stored precision
/// exactly (no rounding, no overflow).
pub fn check_amount(value: &str) -> Result<(), AmountError> {
    mc_rules::check_amount(value).map_err(|problem| AmountError::new(problem, value))
}

/// Why an upload or a record was refused (HTTP 400). Each variant has
/// its [`Code`]; the message is the `Display` text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    /// `invalid_request`
    #[error("the file is empty")]
    EmptyFile,
    /// `description_required` when missing or blank, `invalid_request`
    /// when too long.
    #[error(transparent)]
    Description(DescriptionError),
    /// `amounts_required`
    #[error(transparent)]
    AmountsRequired(MissingAmount),
    /// `invalid_amount`
    #[error(transparent)]
    InvalidAmount(AmountError),
    /// `invalid_currency`
    #[error(transparent)]
    InvalidCurrency(CurrencyError),
    /// A new document breaking one or more rules: the first one's code.
    #[error("{0}")]
    NewDocument(Problems),
}

/// Every rule a new document breaks, in the order of
/// [`mc_rules::check_new_document`]; never empty. Its text is each
/// problem's message, joined with `"; "`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problems(Vec<Problem>);

impl Problems {
    /// The first problem's code.
    pub fn code(&self) -> Code {
        self.0.first().map_or(Code::InvalidRequest, Problem::code)
    }

    pub fn as_slice(&self) -> &[Problem] {
        &self.0
    }
}

impl std::fmt::Display for Problems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&mc_rules::message(&self.0))
    }
}

impl Rejection {
    pub fn code(&self) -> Code {
        match self {
            Rejection::EmptyFile | Rejection::Description(DescriptionError::TooLong(_)) => {
                Code::InvalidRequest
            }
            Rejection::Description(DescriptionError::Missing | DescriptionError::Blank) => {
                Code::DescriptionRequired
            }
            Rejection::AmountsRequired(_) => Code::AmountsRequired,
            Rejection::InvalidAmount(_) => Code::InvalidAmount,
            Rejection::InvalidCurrency(_) => Code::InvalidCurrency,
            Rejection::NewDocument(problems) => problems.code(),
        }
    }
}

/// An amount the record kind needs is not there.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MissingAmount {
    #[error("amount is required for kind {0:?}")]
    Record(String),
}

/// Why a currency is unusable; the text is the shared rule's
/// ([`mc_rules::Problem`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CurrencyError {
    /// The value as the caller shows it.
    NotIso(String),
    Missing,
}

impl std::fmt::Display for CurrencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CurrencyError::NotIso(currency) => Problem::CurrencyNotIso(currency.clone()).fmt(f),
            CurrencyError::Missing => Problem::CurrencyMissing.fmt(f),
        }
    }
}

impl std::error::Error for CurrencyError {}

/// Check what a new document from a bot or the web UI must carry, with
/// the rules shared with `mc` ([`mc_rules::check_new_document`]): a
/// description; amounts that are decimals with an ISO currency and fit the
/// stored precision; at least one amount for a bill, invoice or receipt; a
/// closing balance for a statement. Every broken rule is reported, in that
/// order. `metadata` is as sent (before [`crate::ingest::normalize`]).
/// Inbox drops and duplicates of stored bytes are not checked (see
/// [`crate::ingest::Origin`]).
pub fn check_new_document(
    description: &Result<Description, DescriptionError>,
    metadata: &Metadata,
) -> Result<(), Rejection> {
    let description = description.as_ref().err().map(DescriptionError::problem);
    let amounts: Vec<NewAmount> = metadata
        .amounts
        .iter()
        .map(|a| NewAmount {
            label: a.label.as_deref(),
            amount: &a.amount,
            currency: a.currency.as_deref(),
        })
        .collect();
    let problems =
        mc_rules::check_new_document_with(description, metadata.doc_type.as_deref(), &amounts);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Rejection::NewDocument(Problems(problems)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::Amount;

    fn amount(label: Option<&str>, value: &str) -> Amount {
        Amount {
            label: label.map(str::to_owned),
            amount: value.to_owned(),
            currency: Some("CAD".to_owned()),
        }
    }

    fn document(doc_type: &str, amounts: Vec<Amount>) -> Metadata {
        Metadata {
            doc_type: Some(doc_type.to_owned()),
            amounts,
            ..Metadata::default()
        }
    }

    fn described() -> Result<Description, DescriptionError> {
        Ok(Description::parse("A document.").unwrap())
    }

    fn rejection(
        description: Result<Description, DescriptionError>,
        metadata: Metadata,
    ) -> (&'static str, String) {
        let rejection = check_new_document(&description, &metadata).unwrap_err();
        (rejection.code().as_str(), rejection.to_string())
    }

    #[test]
    fn a_new_document_needs_a_description() {
        assert_eq!(
            rejection(Err(DescriptionError::Missing), Metadata::default()),
            (
                "description_required",
                "description is required: a short plain-text summary of the file".into()
            )
        );
        assert_eq!(
            rejection(Err(DescriptionError::Blank), Metadata::default()),
            (
                "description_required",
                "description must not be blank".into()
            )
        );
        assert_eq!(
            check_new_document(&described(), &Metadata::default()),
            Ok(())
        );
    }

    #[test]
    fn bills_invoices_and_receipts_need_an_amount_in_any_case() {
        for doc_type in ["bill", "Invoice", "RECEIPT"] {
            let (code, message) = rejection(described(), document(doc_type, Vec::new()));
            assert_eq!(code, "amounts_required", "{doc_type}");
            assert_eq!(
                message,
                format!(
                    "doc_type {:?} needs at least one amount, e.g. amounts \
                     [{{\"label\": \"total\", \"amount\": \"42.50\", \"currency\": \"CAD\"}}]",
                    doc_type.to_lowercase()
                )
            );
            assert_eq!(
                check_new_document(&described(), &document(doc_type, vec![amount(None, "1")])),
                Ok(()),
                "{doc_type}"
            );
        }
    }

    #[test]
    fn a_statement_needs_its_closing_balance() {
        for amounts in [
            Vec::new(),
            vec![amount(Some("due"), "5"), amount(None, "7")],
        ] {
            assert_eq!(
                rejection(described(), document("Statement", amounts)),
                (
                    "amounts_required",
                    "doc_type \"statement\" needs its closing balance: an amount labelled \
                     \"balance\", \"closing balance\" or \"closing\", e.g. amounts \
                     [{\"label\": \"balance\", \"amount\": \"1234.56\", \"currency\": \"CAD\"}]"
                        .into()
                )
            );
        }
        for label in [
            "balance",
            "Balance",
            "closing",
            " Closing ",
            "closing balance",
            "CLOSING  BALANCE",
            "closing_balance",
            "closing-balance",
        ] {
            let statement = document(
                "statement",
                vec![amount(Some("due"), "5"), amount(Some(label), "7")],
            );
            assert_eq!(
                check_new_document(&described(), &statement),
                Ok(()),
                "{label}"
            );
        }
    }

    #[test]
    fn other_documents_need_no_amounts() {
        for metadata in [
            Metadata::default(),
            document("letter", Vec::new()),
            document("bills", Vec::new()),
        ] {
            assert_eq!(check_new_document(&described(), &metadata), Ok(()));
        }
    }

    #[test]
    fn a_new_document_amount_must_fit_the_stored_precision() {
        assert_eq!(
            rejection(
                described(),
                document("letter", vec![amount(None, "1.00001")])
            ),
            (
                "invalid_amount",
                "amount \"1.00001\" has more than 4 decimal places".into()
            )
        );
    }

    #[test]
    fn decimals() {
        for ok in ["0", "12", "-12.50", "1234567.0001"] {
            assert!(is_decimal(ok), "{ok}");
        }
        for bad in ["", "-", "1.", ".5", "1,5", "1e3", "12.5.0", "+1", " 1"] {
            assert!(!is_decimal(bad), "{bad}");
        }
    }

    #[test]
    fn amounts_fit_the_stored_precision() {
        for ok in [
            "0",
            "-12.50",
            "1234.5678",
            "999999999999999.9999",
            "-999999999999999",
            "000000000000000001.5",
        ] {
            assert_eq!(check_amount(ok), Ok(()), "{ok}");
        }
        assert_eq!(
            check_amount("12,50"),
            Err(AmountError::NotDecimal("12,50".into()))
        );
        assert_eq!(
            check_amount("1.23456").map_err(|e| e.to_string()),
            Err("amount \"1.23456\" has more than 4 decimal places".into())
        );
        assert_eq!(
            check_amount("-1234567890123456").map_err(|e| e.to_string()),
            Err(
                "amount \"-1234567890123456\" has more than 15 digits before the decimal point"
                    .into()
            )
        );
    }
}

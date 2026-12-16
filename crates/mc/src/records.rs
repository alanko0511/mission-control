//! `mc records add`: the server's money rules for records, checked before
//! the batch is sent.

use mc_rules::{AmountProblem, RecordProblem, check_record_money};
use serde_json::Value;

use crate::error::{Error, Result};

/// Check each record's amount and currency in order, as the server does
/// after a record's kind, source and external_id. At the first record
/// whose earlier fields the server would refuse (or that mc cannot read
/// the way the server does), mc stops checking and sends the batch: the
/// server names that problem itself.
pub fn check(batch: &Value) -> Result<()> {
    let Some(records) = batch.get("records").and_then(Value::as_array) else {
        return Ok(());
    };
    for (index, record) in records.iter().enumerate() {
        let Some(money) = Money::read(record) else {
            return Ok(());
        };
        check_record_money(
            &money.kind,
            money.amount.as_deref(),
            money.currency.as_deref(),
        )
        .map_err(|problem| {
            let message = match &problem {
                RecordProblem::AmountRequired => format!(
                    "kind {:?} needs an \"amount\" and a \"currency\", \
                     e.g. \"amount\": \"-12.50\", \"currency\": \"CAD\"",
                    money.kind
                ),
                RecordProblem::InvalidAmount { amount, problem } => {
                    format!("amount {}", amount_problem(amount, *problem))
                }
                RecordProblem::CurrencyNotIso(currency) => {
                    format!("currency {currency:?} is not a 3-letter code like CAD")
                }
                RecordProblem::CurrencyMissing => {
                    "an \"amount\" needs a \"currency\", e.g. \"CAD\"".to_owned()
                }
            };
            Error::rule(problem.code(), format!("records[{index}]: {message}"))
        })?;
    }
    Ok(())
}

/// Why `amount` is unusable, in mc's words.
fn amount_problem(amount: &str, problem: AmountProblem) -> String {
    match problem {
        AmountProblem::NotDecimal => format!("{amount:?} is not a decimal number like -12.50"),
        AmountProblem::TooPrecise => format!(
            "{amount:?} has more than {} decimal places",
            mc_rules::MAX_DECIMAL_PLACES
        ),
        AmountProblem::TooLarge => format!(
            "{amount:?} has more than {} digits before the decimal point",
            mc_rules::MAX_INTEGER_DIGITS
        ),
    }
}

/// A record's fields as the server's money check sees them.
struct Money {
    /// Trimmed, one of the server's kinds.
    kind: String,
    /// The decimal text: a string trimmed, a number as serde_json prints it.
    amount: Option<String>,
    /// Trimmed, not blank.
    currency: Option<String>,
}

impl Money {
    /// `None` when the server would refuse the record before its money
    /// check, or could not read it at all.
    fn read(record: &Value) -> Option<Money> {
        let kind = record.get("kind")?.as_str()?.trim();
        if !mc_rules::KINDS.contains(&kind) {
            return None;
        }
        match record.get("source") {
            None | Some(Value::Null) => {}
            Some(Value::String(source)) if !source.trim().is_empty() => {}
            Some(_) => return None,
        }
        if record.get("external_id")?.as_str()?.trim().is_empty() {
            return None;
        }
        let amount = match record.get("amount") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.trim().to_owned()),
            Some(Value::Number(number)) => Some(number.to_string()),
            Some(_) => return None,
        };
        let currency = match record.get("currency") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text.trim().to_owned()).filter(|c| !c.is_empty()),
            Some(_) => return None,
        };
        Some(Money {
            kind: kind.to_owned(),
            amount,
            currency,
        })
    }
}

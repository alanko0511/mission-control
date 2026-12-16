//! The one validator for a new document: every problem, in a fixed order,
//! each with its code and its one message text (the server's wording,
//! shared with mc). Expected texts are written out by hand.

use mc_rules::{NewAmount, Problem, check_new_document, message};

fn amount<'a>(label: Option<&'a str>, amount: &'a str, currency: Option<&'a str>) -> NewAmount<'a> {
    NewAmount {
        label,
        amount,
        currency,
    }
}

/// `(code, message)` of each problem, in order.
fn reported(problems: &[Problem]) -> Vec<(&'static str, String)> {
    problems
        .iter()
        .map(|p| (p.code().as_str(), p.to_string()))
        .collect()
}

#[test]
fn a_valid_document_has_no_problems() {
    assert_eq!(check_new_document(Some("A note."), None, &[]), []);
    assert_eq!(
        check_new_document(
            Some("A statement."),
            Some(" Statement "),
            &[amount(Some("Closing_Balance"), " 12.50 ", Some(" cad "))]
        ),
        []
    );
}

#[test]
fn a_too_long_description_and_a_non_decimal_amount_are_both_reported_description_first() {
    let long = "x".repeat(2001);
    assert_eq!(
        reported(&check_new_document(
            Some(&long),
            None,
            &[amount(None, "12,50", Some("CAD"))]
        )),
        [
            (
                "invalid_request",
                "description is 2001 characters long; the maximum is 2000".to_owned()
            ),
            (
                "invalid_amount",
                "amount \"12,50\" is not a decimal number like \"-12.50\"".to_owned()
            ),
        ]
    );
}

#[test]
fn each_amount_reports_format_then_currency_then_precision_in_input_order() {
    assert_eq!(
        reported(&check_new_document(
            Some("A note."),
            None,
            &[
                amount(None, " 1.00001 ", Some("dollars")),
                amount(None, "12,50", None),
                amount(None, "1234567890123456", Some("CAD")),
            ]
        )),
        [
            (
                "invalid_currency",
                "currency \"dollars\" is not an ISO 4217 code like \"CAD\"".to_owned()
            ),
            (
                "invalid_amount",
                "amount \"1.00001\" has more than 4 decimal places".to_owned()
            ),
            (
                "invalid_amount",
                "amount \"12,50\" is not a decimal number like \"-12.50\"".to_owned()
            ),
            (
                "invalid_currency",
                "currency is required when amount is set".to_owned()
            ),
            (
                "invalid_amount",
                "amount \"1234567890123456\" has more than 15 digits before the decimal point"
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn the_description_comes_first_and_the_required_amounts_last() {
    assert_eq!(
        reported(&check_new_document(
            None,
            Some("statement"),
            &[amount(Some("total"), "1.00001", Some("CAD"))]
        )),
        [
            (
                "description_required",
                "description is required: a short plain-text summary of the file".to_owned()
            ),
            (
                "invalid_amount",
                "amount \"1.00001\" has more than 4 decimal places".to_owned()
            ),
            (
                "amounts_required",
                "doc_type \"statement\" needs its closing balance: an amount labelled \
                 \"balance\", \"closing balance\" or \"closing\", e.g. amounts \
                 [{\"label\": \"balance\", \"amount\": \"1234.56\", \"currency\": \"CAD\"}]"
                    .to_owned()
            ),
        ]
    );
    assert_eq!(
        reported(&check_new_document(Some(" \n "), Some(" Invoice "), &[])),
        [
            (
                "description_required",
                "description must not be blank".to_owned()
            ),
            (
                "amounts_required",
                "doc_type \"invoice\" needs at least one amount, e.g. amounts \
                 [{\"label\": \"total\", \"amount\": \"42.50\", \"currency\": \"CAD\"}]"
                    .to_owned()
            ),
        ]
    );
}

#[test]
fn the_message_is_every_problem_in_order_joined_with_semicolons() {
    let problems = check_new_document(Some(" "), None, &[amount(None, "x", Some("CAD"))]);
    assert_eq!(
        message(&problems),
        "description must not be blank; amount \"x\" is not a decimal number like \"-12.50\""
    );
    assert_eq!(message(&[]), "");
}

//! Every rule, table-driven, through the crate's public interface. The
//! expected values are written out by hand from the server's contract
//! (docs/api.md), not computed the way the code computes them.

use mc_rules::{
    AmountProblem, Code, DescriptionProblem, KINDS, MONEY_KINDS, NewAmount, Problem, RecordProblem,
    check_amount, check_description, check_new_document, check_record_money, currency_code,
    is_closing_balance, is_decimal,
};

#[test]
fn codes_have_stable_names() {
    for (code, name) in [
        (Code::InvalidRequest, "invalid_request"),
        (Code::DescriptionRequired, "description_required"),
        (Code::AmountsRequired, "amounts_required"),
        (Code::InvalidAmount, "invalid_amount"),
        (Code::InvalidCurrency, "invalid_currency"),
    ] {
        assert_eq!(code.as_str(), name);
    }
}

#[test]
fn decimals_are_an_optional_minus_digits_and_optional_fraction() {
    for ok in ["0", "12", "-12.50", "1234567.0001", "007", "-0.0"] {
        assert!(is_decimal(ok), "{ok}");
    }
    for bad in [
        "", "-", "1.", ".5", "-.5", "1,5", "12,50", "1e3", "12.5.0", "+1", " 1", "1 ", "--1", "١",
    ] {
        assert!(!is_decimal(bad), "{bad:?}");
    }
}

#[test]
fn amounts_fit_numeric_19_4_exactly() {
    use AmountProblem::*;
    for (amount, verdict) in [
        ("0", Ok(())),
        ("-12.50", Ok(())),
        // 4 decimals fit, 5 do not; trailing zeros count.
        ("1.2345", Ok(())),
        ("-1.2345", Ok(())),
        ("1.23456", Err(TooPrecise)),
        ("-1.23456", Err(TooPrecise)),
        ("1.0000", Ok(())),
        ("1.00000", Err(TooPrecise)),
        // 15 integer digits fit, 16 do not; leading zeros are free; the
        // sign is not a digit.
        ("999999999999999", Ok(())),
        ("-999999999999999.9999", Ok(())),
        ("1000000000000000", Err(TooLarge)),
        ("-1000000000000000", Err(TooLarge)),
        ("000000000000000001.5", Ok(())),
        // Not a number at all wins over the size checks.
        ("12,50", Err(NotDecimal)),
        ("1.000000,0", Err(NotDecimal)),
        ("", Err(NotDecimal)),
    ] {
        assert_eq!(check_amount(amount), verdict, "{amount:?}");
    }
}

#[test]
fn currencies_are_three_ascii_letters_in_any_case() {
    for (raw, code) in [
        ("CAD", Some("CAD")),
        ("cad", Some("CAD")),
        (" Eur ", Some("EUR")),
        ("CA", None),
        ("CADD", None),
        ("C4D", None),
        ("", None),
        ("dollars", None),
        ("ÄBC", None),
    ] {
        assert_eq!(currency_code(raw).as_deref(), code, "{raw:?}");
    }
}

#[test]
fn closing_balance_labels_are_normalised() {
    for label in [
        "balance",
        "Balance",
        "closing",
        "  CLOSING  ",
        "closing balance",
        "Closing Balance",
        "CLOSING  BALANCE",
        "closing_balance",
        "closing-balance",
        "\tclosing\nbalance ",
    ] {
        assert!(is_closing_balance(Some(label)), "{label:?}");
    }
    for label in [
        None,
        Some(""),
        Some("total"),
        Some("due"),
        Some("opening balance"),
        Some("balances"),
    ] {
        assert!(!is_closing_balance(label), "{label:?}");
    }
}

/// A document type, its amounts and the expected problems.
type DocumentCase<'a> = (Option<&'a str>, Vec<NewAmount<'a>>, Vec<Problem>);

fn amount<'a>(label: Option<&'a str>, amount: &'a str) -> NewAmount<'a> {
    NewAmount {
        label,
        amount,
        currency: Some("CAD"),
    }
}

#[test]
fn document_amounts() {
    use Problem::*;
    let needs = |doc_type: &str| AmountRequired {
        doc_type: doc_type.to_owned(),
    };
    let cases: Vec<DocumentCase> = vec![
        // No type, or a type without rules: anything goes.
        (None, vec![], vec![]),
        (Some("letter"), vec![], vec![]),
        (Some("bills"), vec![], vec![]),
        (Some(""), vec![], vec![]),
        // Bills, invoices and receipts need one amount; type in any case, trimmed.
        (Some("bill"), vec![], vec![needs("bill")]),
        (Some(" Invoice "), vec![], vec![needs("invoice")]),
        (Some("RECEIPT"), vec![], vec![needs("receipt")]),
        (Some("bill"), vec![amount(None, "1")], vec![]),
        (Some("receipt"), vec![amount(Some("tax"), "0.30")], vec![]),
        // A statement needs a closing balance.
        (Some("statement"), vec![], vec![ClosingBalanceRequired]),
        (
            Some(" Statement"),
            vec![amount(Some("total"), "5"), amount(None, "7")],
            vec![ClosingBalanceRequired],
        ),
        (
            Some("STATEMENT"),
            vec![
                amount(Some("due"), "5"),
                amount(Some("Closing Balance"), "7"),
            ],
            vec![],
        ),
        // Precision is checked for every type, before the type's rule.
        (
            Some("letter"),
            vec![amount(None, "1.00001")],
            vec![InvalidAmount {
                amount: "1.00001".into(),
                problem: AmountProblem::TooPrecise,
            }],
        ),
        (
            Some("statement"),
            vec![amount(Some("total"), " 1234567890123456 ")],
            vec![
                InvalidAmount {
                    amount: "1234567890123456".into(),
                    problem: AmountProblem::TooLarge,
                },
                ClosingBalanceRequired,
            ],
        ),
    ];
    for (doc_type, amounts, verdict) in cases {
        assert_eq!(
            check_new_document(Some("A document."), doc_type, &amounts),
            verdict,
            "{doc_type:?} {amounts:?}"
        );
    }
}

#[test]
fn document_problems_have_codes() {
    for (problem, code) in [
        (Problem::DescriptionMissing, Code::DescriptionRequired),
        (Problem::DescriptionBlank, Code::DescriptionRequired),
        (Problem::DescriptionTooLong(2001), Code::InvalidRequest),
        (Problem::CurrencyMissing, Code::InvalidCurrency),
        (Problem::CurrencyNotIso("CA".into()), Code::InvalidCurrency),
    ] {
        assert_eq!(problem.code(), code, "{problem:?}");
    }
    assert_eq!(
        Problem::ClosingBalanceRequired.code(),
        Code::AmountsRequired
    );
    assert_eq!(
        Problem::AmountRequired {
            doc_type: "bill".into()
        }
        .code(),
        Code::AmountsRequired
    );
    assert_eq!(
        Problem::InvalidAmount {
            amount: "1.00001".into(),
            problem: AmountProblem::TooPrecise
        }
        .code(),
        Code::InvalidAmount
    );
}

#[test]
fn record_kinds() {
    assert_eq!(
        KINDS,
        [
            "transaction",
            "balance",
            "bill",
            "usage",
            "order",
            "tax_room"
        ]
    );
    assert_eq!(
        MONEY_KINDS,
        ["transaction", "balance", "bill", "order", "tax_room"]
    );
}

fn bad_amount(amount: &str, problem: AmountProblem) -> RecordProblem {
    RecordProblem::InvalidAmount {
        amount: amount.to_owned(),
        problem,
    }
}

fn not_iso(currency: &str) -> RecordProblem {
    RecordProblem::CurrencyNotIso(currency.to_owned())
}

#[test]
fn record_money() {
    use RecordProblem::*;
    for (kind, amount, currency, verdict) in [
        // Money kinds need an amount; usage does not.
        ("transaction", None, None, Err(AmountRequired)),
        ("balance", None, Some("CAD"), Err(AmountRequired)),
        ("bill", None, None, Err(AmountRequired)),
        ("order", None, None, Err(AmountRequired)),
        ("tax_room", None, None, Err(AmountRequired)),
        ("usage", None, None, Ok(None)),
        ("usage", None, Some("cad"), Ok(Some("CAD"))),
        // Kinds match exactly: the caller trims, case is not folded.
        ("Transaction", None, None, Ok(None)),
        // An amount must fit and needs an ISO currency.
        ("transaction", Some("-12.50"), Some("cad"), Ok(Some("CAD"))),
        ("usage", Some("412.5"), Some("CAD"), Ok(Some("CAD"))),
        (
            "transaction",
            Some("12,50"),
            Some("CAD"),
            Err(bad_amount("12,50", AmountProblem::NotDecimal)),
        ),
        (
            "transaction",
            Some("1.00000"),
            Some("CAD"),
            Err(bad_amount("1.00000", AmountProblem::TooPrecise)),
        ),
        (
            "transaction",
            Some("1"),
            Some("dollars"),
            Err(not_iso("dollars")),
        ),
        ("transaction", Some("1"), None, Err(CurrencyMissing)),
        // A bad amount is reported before a bad currency.
        (
            "balance",
            Some("x"),
            Some("x"),
            Err(bad_amount("x", AmountProblem::NotDecimal)),
        ),
        // A bad currency is refused even without an amount.
        ("usage", None, Some("kilowatt"), Err(not_iso("kilowatt"))),
    ] {
        assert_eq!(
            check_record_money(kind, amount, currency).map(|c| c.map(|c| c.to_owned())),
            verdict.map(|c: Option<&str>| c.map(str::to_owned)),
            "{kind} {amount:?} {currency:?}"
        );
    }
}

#[test]
fn record_problems_have_codes() {
    for (problem, code) in [
        (RecordProblem::AmountRequired, Code::AmountsRequired),
        (
            bad_amount("1234567890123456", AmountProblem::TooLarge),
            Code::InvalidAmount,
        ),
        (not_iso("dollars"), Code::InvalidCurrency),
        (RecordProblem::CurrencyMissing, Code::InvalidCurrency),
    ] {
        assert_eq!(problem.code(), code, "{problem:?}");
    }
}

#[test]
fn descriptions_are_trimmed_not_blank_and_at_most_2000_characters() {
    assert_eq!(check_description("  A bill.\n"), Ok("A bill."));
    for blank in ["", "   ", "\n\t \r\n"] {
        assert_eq!(check_description(blank), Err(DescriptionProblem::Blank));
    }
    let longest = "é".repeat(2000);
    assert_eq!(check_description(&longest), Ok(longest.as_str()));
    assert_eq!(
        check_description(&format!(" {longest}x ")),
        Err(DescriptionProblem::TooLong(2001))
    );
    assert_eq!(DescriptionProblem::Blank.code(), Code::DescriptionRequired);
    assert_eq!(
        DescriptionProblem::TooLong(2001).code(),
        Code::InvalidRequest
    );
}

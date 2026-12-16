//! Properties of the shared rules over generated input: the table tests in
//! `rules.rs` pin examples, these check that the rules hold for every
//! amount, currency and label shape, not just the ones written out.

use mc_rules::{
    AmountProblem, Code, MAX_DECIMAL_PLACES, MAX_INTEGER_DIGITS, NewAmount, Problem, check_amount,
    check_new_document, check_record_money, currency_code, is_closing_balance, is_decimal,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

/// 256 cases per property; a failing case is saved under
/// `proptest-regressions/` next to the tests and replayed first.
fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 256,
        // Tests run in the package root.
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/proptest-regressions/properties.txt",
        ))),
        ..ProptestConfig::default()
    }
}

// --- strategies --------------------------------------------------------------

fn sign() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just(""), Just("-")]
}

/// `len` decimal digits.
fn digits(len: impl Into<proptest::sample::SizeRange>) -> impl Strategy<Value = String> {
    vec(proptest::char::range('0', '9'), len).prop_map(|d| d.into_iter().collect())
}

/// An integer part of `min..=max` significant digits (no leading zero;
/// zero digits is a lone `0`).
fn integer(min: usize, max: usize) -> impl Strategy<Value = String> {
    (min..=max).prop_flat_map(|len| match len {
        0 => Just("0".to_owned()).boxed(),
        len => (proptest::char::range('1', '9'), digits(len - 1))
            .prop_map(|(first, rest)| format!("{first}{rest}"))
            .boxed(),
    })
}

/// Leading zeros, which the integer-digit limit does not count.
fn leading_zeros() -> impl Strategy<Value = String> {
    (0usize..=3).prop_map(|n| "0".repeat(n))
}

/// A fraction of `min..=max` digits, often ending in zeros (`1.50000`
/// is as precise as `1.50001` to the stored column).
fn fraction(min: usize, max: usize) -> impl Strategy<Value = String> {
    prop_oneof![
        digits(min..=max),
        (0..=max, min..=max).prop_flat_map(|(kept, len)| {
            digits(kept.min(len)).prop_map(move |d| format!("{d:0<len$}"))
        }),
    ]
}

/// Generated parts of an amount and its text.
#[derive(Debug, Clone)]
struct Parts {
    sign: &'static str,
    zeros: String,
    integer: String,
    fraction: Option<String>,
}

impl Parts {
    fn text(&self) -> String {
        let fraction = self.fraction.as_ref().map(|f| format!(".{f}"));
        format!(
            "{}{}{}{}",
            self.sign,
            self.zeros,
            self.integer,
            fraction.unwrap_or_default()
        )
    }

    /// Significant integer digits, from the generated parts.
    fn integer_digits(&self) -> usize {
        self.integer.trim_start_matches('0').len()
    }

    fn decimal_places(&self) -> usize {
        self.fraction.as_ref().map_or(0, String::len)
    }
}

/// An amount of `integer` significant digits and `places` decimals.
fn amount(integer_digits: (usize, usize), places: (usize, usize)) -> impl Strategy<Value = Parts> {
    let fraction = match places {
        (0, max) => proptest::option::of(fraction(1, max.max(1))).boxed(),
        (min, max) => fraction(min, max).prop_map(Some).boxed(),
    };
    (
        sign(),
        leading_zeros(),
        integer(integer_digits.0, integer_digits.1),
        fraction,
    )
        .prop_map(|(sign, zeros, integer, fraction)| Parts {
            sign,
            zeros,
            integer,
            fraction,
        })
}

/// An amount inside the limits: up to 15 integer digits, 4 decimals.
fn fitting_amount() -> impl Strategy<Value = Parts> {
    amount((0, MAX_INTEGER_DIGITS), (0, MAX_DECIMAL_PLACES))
}

/// Whitespace `trim` removes.
fn padding() -> impl Strategy<Value = String> {
    vec(prop_oneof![Just(' '), Just('\t'), Just('\n')], 0..=3).prop_map(|p| p.into_iter().collect())
}

/// `word` with each letter in a random case.
fn any_case(word: &'static str) -> impl Strategy<Value = String> {
    vec(any::<bool>(), word.len()).prop_map(move |upper| {
        word.chars()
            .zip(upper)
            .map(|(c, up)| if up { c.to_ascii_uppercase() } else { c })
            .collect()
    })
}

fn one_of(words: &'static [&'static str]) -> impl Strategy<Value = &'static str> {
    proptest::sample::select(words)
}

fn ascii_letter() -> impl Strategy<Value = char> {
    prop_oneof![
        proptest::char::range('a', 'z'),
        proptest::char::range('A', 'Z')
    ]
}

fn letters(len: impl Into<proptest::sample::SizeRange>) -> impl Strategy<Value = String> {
    vec(ascii_letter(), len).prop_map(|l| l.into_iter().collect())
}

/// Something that is not a 3-letter ASCII code, even trimmed.
fn not_a_currency() -> impl Strategy<Value = String> {
    prop_oneof![
        letters(0..=2),
        letters(4..=6),
        // A digit in place of a letter.
        (letters(2), proptest::char::range('0', '9'), 0usize..3).prop_map(|(l, d, at)| {
            let mut code: Vec<char> = l.chars().collect();
            code.insert(at, d);
            code.into_iter().collect()
        }),
        // A non-ASCII letter: accented, sharp s, full-width.
        (
            letters(2),
            one_of(&["é", "Ü", "ß", "Ｃ", "ｃ", "Ø"]),
            0usize..3
        )
            .prop_map(|(l, other, at)| {
                let mut code: Vec<String> = l.chars().map(String::from).collect();
                code.insert(at, other.to_owned());
                code.concat()
            }),
        // A space inside the code.
        (letters(3), 1usize..3).prop_map(|(l, at)| format!("{} {}", &l[..at], &l[at..])),
    ]
}

/// Separators the closing-balance matcher reads as one space.
fn separator() -> impl Strategy<Value = String> {
    vec(one_of(&[" ", "  ", "\t", "_", "-"]), 1..=3).prop_map(|s| s.concat())
}

/// A closing-balance label as people write it: any case, words joined by
/// any run of separators, padded with them.
fn closing_balance_label() -> impl Strategy<Value = String> {
    let words = prop_oneof![
        any_case("balance").prop_map(|w| vec![w]),
        (any_case("closing"), any_case("balance")).prop_map(|(a, b)| vec![a, b]),
        any_case("closing").prop_map(|w| vec![w]),
    ];
    let pad = prop_oneof![Just(String::new()), separator()];
    (words, separator(), pad.clone(), pad)
        .prop_map(|(words, sep, before, after)| format!("{before}{}{after}", words.join(&sep)))
}

/// A label that only contains a closing-balance word inside a longer
/// word, or next to other words.
fn not_a_closing_balance_label() -> impl Strategy<Value = String> {
    let word = || one_of(&["balance", "closing", "closing balance"]);
    prop_oneof![
        (letters(1..=3), word()).prop_map(|(glued, w)| format!("{glued}{w}")),
        (word(), letters(1..=3)).prop_map(|(w, glued)| format!("{w}{glued}")),
        Just("closingbalance".to_owned()),
        (word(), one_of(&["opening", "due", "total"]), separator())
            .prop_map(|(w, other, sep)| format!("{other}{sep}{w}")),
        (word(), one_of(&["due", "date", "total"]), separator())
            .prop_map(|(w, other, sep)| format!("{w}{sep}{other}")),
    ]
}

fn document_amount<'a>(label: Option<&'a str>, amount: &'a str) -> NewAmount<'a> {
    NewAmount {
        label,
        amount,
        currency: Some("CAD"),
    }
}

/// The problems of a described new document with these amounts.
fn document_problems(doc_type: Option<&str>, amounts: &[NewAmount]) -> Vec<Problem> {
    check_new_document(Some("A document."), doc_type, amounts)
}

fn codes(problems: &[Problem]) -> Vec<Code> {
    problems.iter().map(Problem::code).collect()
}

// --- properties --------------------------------------------------------------

proptest! {
    #![proptest_config(config())]

    /// 1. Every amount the grammar allows passes, and the check reads the
    /// same parts back: it has room for one more decimal exactly when the
    /// amount has fewer than 4, and for one more integer digit exactly
    /// when it has fewer than 15.
    #[test]
    fn amounts_inside_the_limits_are_accepted_with_their_parts(parts in fitting_amount()) {
        let text = parts.text();
        prop_assert!(is_decimal(&text), "{text:?}");
        prop_assert_eq!(check_amount(&text), Ok(()), "{:?}", text);

        let point = if parts.fraction.is_some() { "" } else { "." };
        let one_more_decimal = check_amount(&format!("{text}{point}1"));
        prop_assert_eq!(
            one_more_decimal.is_ok(),
            parts.decimal_places() < MAX_DECIMAL_PLACES,
            "{:?}: {:?}", text, one_more_decimal
        );

        // A 9 in front of the significant digits (leading zeros dropped).
        let one_more_digit = Parts { zeros: String::new(), integer: format!("9{}", parts.integer), ..parts.clone() };
        let one_more_digit = check_amount(&one_more_digit.text());
        prop_assert_eq!(
            one_more_digit.is_ok(),
            parts.integer_digits() < MAX_INTEGER_DIGITS,
            "{:?}: {:?}", text, one_more_digit
        );
    }

    /// 2. Five or more decimals (trailing zeros too) are too precise.
    #[test]
    fn five_or_more_decimals_are_too_precise(
        parts in amount((0, MAX_INTEGER_DIGITS), (MAX_DECIMAL_PLACES + 1, 8)),
    ) {
        let text = parts.text();
        prop_assert_eq!(check_amount(&text), Err(AmountProblem::TooPrecise), "{:?}", text);
        let problems = document_problems(None, &[document_amount(None, &text)]);
        prop_assert_eq!(codes(&problems), [Code::InvalidAmount]);
    }

    /// 2. Sixteen or more integer digits (leading zeros not counted) are
    /// too large.
    #[test]
    fn sixteen_or_more_integer_digits_are_too_large(
        parts in amount((MAX_INTEGER_DIGITS + 1, 20), (0, MAX_DECIMAL_PLACES)),
    ) {
        let text = parts.text();
        prop_assert_eq!(check_amount(&text), Err(AmountProblem::TooLarge), "{:?}", text);
        let problems = document_problems(None, &[document_amount(None, &text)]);
        prop_assert_eq!(codes(&problems), [Code::InvalidAmount]);
    }

    /// 2. Too precise is named before too large.
    #[test]
    fn too_precise_wins_over_too_large(
        parts in amount((MAX_INTEGER_DIGITS + 1, 20), (MAX_DECIMAL_PLACES + 1, 8)),
    ) {
        prop_assert_eq!(check_amount(&parts.text()), Err(AmountProblem::TooPrecise));
    }

    /// 2. Exactly at the limits: 15 integer digits and 4 decimals.
    #[test]
    fn amounts_exactly_at_the_limits_are_accepted(
        parts in amount((MAX_INTEGER_DIGITS, MAX_INTEGER_DIGITS), (MAX_DECIMAL_PLACES, MAX_DECIMAL_PLACES)),
    ) {
        prop_assert_eq!(check_amount(&parts.text()), Ok(()));
    }

    /// 2. `check_amount` takes trimmed text: padding or a `+` makes it no
    /// decimal. A new document's amounts are trimmed first, a record's
    /// are not (the caller trims).
    #[test]
    fn amounts_are_checked_trimmed(
        parts in fitting_amount(),
        before in padding(),
        after in padding(),
    ) {
        let text = parts.text();
        let padded = format!("{before}{text}{after}");
        let expected = if padded == text { Ok(()) } else { Err(AmountProblem::NotDecimal) };
        prop_assert_eq!(check_amount(&padded), expected);
        prop_assert_eq!(
            check_record_money("transaction", Some(&padded), Some("CAD")).is_ok(),
            padded == text
        );
        prop_assert_eq!(document_problems(None, &[document_amount(None, &padded)]), []);
        prop_assert_eq!(
            check_amount(&format!("+{}", text.trim_start_matches('-'))),
            Err(AmountProblem::NotDecimal)
        );
    }

    /// 3. Any three ASCII letters, any case, padded: an upper-case code,
    /// and normalising it again changes nothing.
    #[test]
    fn three_ascii_letters_are_a_currency(code in letters(3), before in padding(), after in padding()) {
        let normalised = currency_code(&format!("{before}{code}{after}"));
        prop_assert_eq!(normalised.clone(), Some(code.to_ascii_uppercase()));
        if let Some(normalised) = normalised {
            prop_assert_eq!(currency_code(&normalised), Some(normalised.clone()));
        }
    }

    /// 3. Anything else is no currency, padded or not.
    #[test]
    fn anything_else_is_no_currency(code in not_a_currency(), before in padding(), after in padding()) {
        prop_assert_eq!(currency_code(&format!("{before}{code}{after}")), None, "{:?}", code);
        prop_assert_eq!(
            check_record_money("transaction", Some("1"), Some(&code)).map_err(|p| p.code()),
            Err(Code::InvalidCurrency)
        );
    }

    /// 4. A bill, invoice or receipt in any case, padded, needs an amount.
    #[test]
    fn documents_needing_an_amount_match_in_any_case(
        doc_type in one_of(&["bill", "invoice", "receipt"]).prop_flat_map(any_case),
        before in padding(),
        after in padding(),
        parts in fitting_amount(),
    ) {
        let padded = format!("{before}{doc_type}{after}");
        prop_assert_eq!(
            document_problems(Some(&padded), &[]),
            [Problem::AmountRequired { doc_type: doc_type.to_ascii_lowercase() }]
        );
        let text = parts.text();
        prop_assert_eq!(document_problems(Some(&padded), &[document_amount(None, &text)]), []);
    }

    /// 4. Other document types need none, even ones that contain those
    /// words.
    #[test]
    fn other_documents_need_no_amount(
        word in one_of(&["bill", "invoice", "receipt", "statement"]),
        glued in letters(1..=3),
        prefix in any::<bool>(),
    ) {
        let doc_type = if prefix { format!("{glued}{word}") } else { format!("{word}{glued}") };
        prop_assert_eq!(document_problems(Some(&doc_type), &[]), []);
    }

    /// 4. The closing-balance labels match under case, padding, `_`, `-`
    /// and runs of spaces, and a statement with one is complete.
    #[test]
    fn closing_balance_labels_match_loosely(
        label in closing_balance_label(),
        statement in any_case("statement"),
        before in padding(),
    ) {
        prop_assert!(is_closing_balance(Some(&label)), "{label:?}");
        prop_assert_eq!(
            document_problems(
                Some(&format!("{before}{statement}")),
                &[document_amount(Some("total"), "1"), document_amount(Some(&label), "2")],
            ),
            []
        );
    }

    /// 4. A word that merely contains one of them, or one next to other
    /// words, is not a closing balance.
    #[test]
    fn other_labels_are_no_closing_balance(label in not_a_closing_balance_label()) {
        prop_assert!(!is_closing_balance(Some(&label)), "{label:?}");
        prop_assert_eq!(
            document_problems(Some("statement"), &[document_amount(Some(&label), "1")]),
            [Problem::ClosingBalanceRequired]
        );
    }
}

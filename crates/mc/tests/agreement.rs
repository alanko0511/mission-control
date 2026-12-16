//! mc and the server give every new document the same verdict. One
//! generator makes documents with a mix of good and bad parts; each is
//! written as `mc upload --dry-run` arguments (mc checks locally, sends
//! nothing) and as the metadata the server's upload checks see
//! (in-process: no HTTP, no database). Both must accept it or report the
//! same code and the same message (every problem, in order). `parity.rs`
//! does the same over HTTP for hand-picked cases.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, bail};
use mission_control::description::Description;
use mission_control::ingest::{Amount, Metadata};
use mission_control::validation::check_new_document;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::test_runner::{FileFailurePersistence, TestCaseError, TestRunner};

/// 256 cases; a failing case is saved under `proptest-regressions/` next
/// to the tests (cargo runs them in the package root) and replayed first.
fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 256,
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "tests/proptest-regressions/agreement.txt",
        ))),
        ..ProptestConfig::default()
    }
}

/// A new document as a bot would describe it.
#[derive(Debug, Clone)]
struct Document {
    description: Option<&'static str>,
    doc_type: Option<&'static str>,
    amounts: Vec<Line>,
}

#[derive(Debug, Clone)]
struct Line {
    label: Option<&'static str>,
    amount: String,
    currency: Option<&'static str>,
}

// --- the shared generator ----------------------------------------------------

fn description() -> impl Strategy<Value = Option<&'static str>> {
    prop_oneof![
        3 => Just(Some("A bill from the utility.")),
        1 => Just(None),
        1 => select(&["", "  ", "\t"][..]).prop_map(Some),
    ]
}

/// Types that need amounts, a statement, others, in any case and padded.
fn doc_type() -> impl Strategy<Value = Option<&'static str>> {
    proptest::option::of(select(
        &[
            "bill",
            " Invoice ",
            "RECEIPT",
            "statement",
            "Statement ",
            "letter",
            "bills",
            "",
            " ",
        ][..],
    ))
}

/// A decimal that fits, one that does not, or no decimal at all.
fn amount() -> impl Strategy<Value = String> {
    let digits = |len: std::ops::RangeInclusive<usize>| {
        vec(proptest::char::range('0', '9'), len).prop_map(|d| d.into_iter().collect::<String>())
    };
    let fitting = (
        select(&["", "-"][..]),
        digits(1..=15),
        proptest::option::of(digits(1..=4)),
    )
        .prop_map(|(sign, whole, fraction)| match fraction {
            Some(fraction) => format!("{sign}{whole}.{fraction}"),
            None => format!("{sign}{whole}"),
        });
    prop_oneof![
        4 => fitting,
        1 => (digits(1..=3), digits(5..=6)).prop_map(|(w, f)| format!("{w}.{f}")),
        1 => digits(16..=17),
        1 => select(&["12,50", "1e3", "+1", ".5", "1.", "", " ", "1 000"][..]).prop_map(str::to_owned),
        1 => select(&[" 12.50", "7 ", "\t-3.1\t"][..]).prop_map(str::to_owned),
    ]
}

fn currency() -> impl Strategy<Value = Option<&'static str>> {
    prop_oneof![
        4 => select(&["CAD", "cad", " usd ", "Eur"][..]).prop_map(Some),
        1 => Just(None),
        1 => select(&["", " ", "dollars", "C4D", "ÉUR", "CA D"][..]).prop_map(Some),
    ]
}

/// Labels, some of them a closing balance.
fn label() -> impl Strategy<Value = Option<&'static str>> {
    proptest::option::of(select(
        &[
            "total",
            "due",
            "balance",
            "Closing_Balance",
            " closing ",
            "closing-balance",
            "rebalance",
            "a:b",
            "",
            " ",
        ][..],
    ))
}

fn document() -> impl Strategy<Value = Document> {
    let line = (label(), amount(), currency()).prop_map(|(label, amount, currency)| Line {
        label,
        amount,
        currency,
    });
    (description(), doc_type(), vec(line, 0..=3)).prop_map(|(description, doc_type, amounts)| {
        Document {
            description,
            doc_type,
            amounts,
        }
    })
}

// --- the two sides -----------------------------------------------------------

/// `None` when accepted, else the rejection's code and message.
type Verdict = Option<(String, String)>;

/// `mc upload FILE --dry-run ...`: exit 0 accepts, exit 2 reports
/// `mc: CODE: MESSAGE`.
fn mc_verdict(file: &Path, document: &Document) -> anyhow::Result<Verdict> {
    let mut args = vec![
        "upload".to_owned(),
        file.to_str().context("temp path is not UTF-8")?.to_owned(),
        "--dry-run".to_owned(),
    ];
    if let Some(description) = document.description {
        args.push(format!("--description={description}"));
    }
    if let Some(doc_type) = document.doc_type {
        args.push(format!("--doc-type={doc_type}"));
    }
    for line in &document.amounts {
        // AMT[:CUR[:LABEL]]; an empty CUR is a missing one.
        let mut value = line.amount.clone();
        if line.currency.is_some() || line.label.is_some() {
            value = format!("{value}:{}", line.currency.unwrap_or_default());
        }
        if let Some(label) = line.label {
            value = format!("{value}:{label}");
        }
        args.push(format!("--amount={value}"));
    }
    let home = file.parent().context("temp file has no directory")?;
    let out = Command::new(env!("CARGO_BIN_EXE_mc"))
        .args(&args)
        .env_clear()
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .current_dir(home)
        .stdin(Stdio::null())
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    match out.status.code() {
        Some(0) => Ok(None),
        Some(2) => {
            // The first line is the server's code and message; mc's own
            // hints follow it.
            let reported = stderr
                .lines()
                .next()
                .and_then(|first| first.strip_prefix("mc: "))
                .and_then(|rest| rest.split_once(": "))
                .map(|(code, message)| (code.to_owned(), message.to_owned()));
            reported
                .map(Some)
                .with_context(|| format!("exit 2 without a code: {stderr}"))
        }
        other => bail!("mc {args:?} exited {other:?}: {stderr}"),
    }
}

/// The server's check of a new document's upload, on the metadata as
/// sent: every problem, in order.
fn server_verdict(document: &Document) -> Verdict {
    let metadata = Metadata {
        doc_type: document.doc_type.map(str::to_owned),
        amounts: document
            .amounts
            .iter()
            .map(|line| Amount {
                label: line.label.map(str::to_owned),
                amount: line.amount.clone(),
                currency: line.currency.map(str::to_owned),
            })
            .collect(),
        ..Metadata::default()
    };
    let description = Description::required(document.description);
    check_new_document(&description, &metadata)
        .err()
        .map(|rejection| (rejection.code().as_str().to_owned(), rejection.to_string()))
}

#[test]
fn mc_and_the_server_give_every_document_the_same_verdict() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let file = home.path().join("document.pdf");
    std::fs::write(&file, "%PDF-1.4 agreement")?;
    TestRunner::new(config())
        .run(&document(), |document| {
            let mc =
                mc_verdict(&file, &document).map_err(|e| TestCaseError::fail(format!("{e:#}")))?;
            let server = server_verdict(&document);
            // `AMT:` with an empty CUR is mc's way of giving no currency
            // (it falls back to --currency), while a bot's blank
            // "currency" is one that is not an ISO code: same code, other
            // words. Every other message must match word for word.
            let blank_currency = document
                .amounts
                .iter()
                .any(|line| line.currency.is_some_and(|c| c.trim().is_empty()));
            if blank_currency {
                let code = |verdict: &Verdict| verdict.as_ref().map(|(code, _)| code.clone());
                prop_assert_eq!(code(&mc), code(&server), "{:#?}", document);
            } else {
                prop_assert_eq!(mc, server, "{:#?}", document);
            }
            Ok(())
        })
        .map_err(|e| anyhow::anyhow!("{e}"))
}

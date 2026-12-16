//! mc checks the server's rules for new documents and records itself,
//! before reading the token or sending anything: a broken rule is a usage
//! error (exit 2) naming the server's code. The endpoint here is a dead
//! port, so any request would end in a network error (exit 4) instead.

use anyhow::Context;
use serde_json::json;
use test_support::mc::{Mc, Output};

const SECRET: &str = "mc_rules_token_that_must_never_be_printed";
const DEAD: &str = "http://127.0.0.1:9";

struct Home {
    dir: tempfile::TempDir,
    file: String,
}

fn home() -> anyhow::Result<Home> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bill.pdf");
    std::fs::write(&path, b"%PDF-1.4 bill")?;
    let file = path.to_str().context("temp path is not UTF-8")?.to_owned();
    Ok(Home { dir, file })
}

impl Home {
    fn mc(&self) -> Mc {
        Mc::new(self.dir.path())
            .env("MC_ENDPOINT", DEAD)
            .env("MC_TOKEN", SECRET)
    }

    /// `mc upload FILE ARGS...`, plainly and with `--dry-run`: both must
    /// fail with exit 2 and `mc: <code>: ...` mentioning `needle`.
    async fn upload_refused(&self, args: &[&str], code: &str, needle: &str) -> anyhow::Result<()> {
        for dry_run in [false, true] {
            let mut all = vec!["upload", self.file.as_str()];
            all.extend_from_slice(args);
            if dry_run {
                all.push("--dry-run");
            }
            let out = self.mc().run(&all).await?;
            refused(&out, code, needle, &format!("{all:?}"));
        }
        Ok(())
    }

    /// `mc upload FILE ARGS... --dry-run` passes every local check.
    async fn upload_accepted(&self, args: &[&str]) -> anyhow::Result<()> {
        let mut all = vec!["upload", self.file.as_str()];
        all.extend_from_slice(args);
        all.push("--dry-run");
        let out = self.mc().run(&all).await?;
        out.assert_code(0);
        Ok(())
    }

    async fn records_add(&self, records: serde_json::Value) -> anyhow::Result<Output> {
        self.mc()
            .stdin(json!({ "records": records }).to_string())
            .run(["records", "add"])
            .await
    }
}

fn refused(out: &Output, code: &str, needle: &str, what: &str) {
    out.assert_code(2).assert_hides(SECRET);
    assert!(out.stdout.is_empty(), "{what}: {}", out.stdout());
    let prefix = format!("mc: {code}: ");
    assert!(
        out.stderr.starts_with(&prefix),
        "{what}: expected {prefix:?}, got {}",
        out.stderr
    );
    assert!(
        out.stderr.contains(needle),
        "{what}: {needle:?} not in {}",
        out.stderr
    );
}

#[tokio::test]
async fn upload_needs_a_description() -> anyhow::Result<()> {
    let home = home()?;
    home.upload_refused(&[], "description_required", "description is required")
        .await?;
    home.upload_refused(&["--description", "  "], "description_required", "blank")
        .await?;
    let long = "x".repeat(2001);
    home.upload_refused(&["--description", &long], "invalid_request", "2000")
        .await?;
    Ok(())
}

#[tokio::test]
async fn upload_amounts_must_be_decimals_that_fit() -> anyhow::Result<()> {
    let home = home()?;
    for (amount, needle) in [
        ("12,50:CAD", r#""12,50" is not a decimal number"#),
        ("1e3:CAD", r#""1e3" is not a decimal number"#),
        ("1.00001:CAD", r#""1.00001" has more than 4 decimal places"#),
        ("1.00000:CAD", r#""1.00000" has more than 4 decimal places"#),
        (
            "-1234567890123456:CAD",
            r#""-1234567890123456" has more than 15 digits before the decimal point"#,
        ),
    ] {
        home.upload_refused(
            &["--description", "A note.", "--amount", amount],
            "invalid_amount",
            needle,
        )
        .await?;
    }
    home.upload_accepted(&[
        "--description",
        "A note.",
        "--amount",
        "-999999999999999.9999:CAD",
        "--amount",
        "1.0000:CAD",
    ])
    .await?;
    Ok(())
}

#[tokio::test]
async fn upload_amounts_need_a_currency_code() -> anyhow::Result<()> {
    let home = home()?;
    home.upload_refused(
        &["--description", "A note.", "--amount", "12.50:dollars"],
        "invalid_currency",
        r#"currency "dollars" is not an ISO 4217 code like "CAD""#,
    )
    .await?;
    home.upload_refused(
        &["--description", "A note.", "--amount", "12.50"],
        "invalid_currency",
        "currency is required when amount is set",
    )
    .await?;
    home.upload_refused(
        &[
            "--description",
            "A note.",
            "--amount",
            "12.50",
            "--currency",
            "CA",
        ],
        "invalid_currency",
        r#"currency "CA""#,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn bills_invoices_and_receipts_need_an_amount() -> anyhow::Result<()> {
    let home = home()?;
    for (doc_type, needle) in [
        ("bill", r#"doc_type "bill" needs at least one amount"#),
        (
            " Invoice ",
            r#"doc_type "invoice" needs at least one amount"#,
        ),
        ("RECEIPT", r#"doc_type "receipt" needs at least one amount"#),
    ] {
        home.upload_refused(
            &["--description", "A document.", "--doc-type", doc_type],
            "amounts_required",
            needle,
        )
        .await?;
        home.upload_accepted(&[
            "--description",
            "A document.",
            "--doc-type",
            doc_type,
            "--amount",
            "42.50:CAD:total",
        ])
        .await?;
    }
    for other in ["letter", "bills", " "] {
        home.upload_accepted(&["--description", "A document.", "--doc-type", other])
            .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_statement_needs_its_closing_balance() -> anyhow::Result<()> {
    let home = home()?;
    for amounts in [vec![], vec!["--amount", "12.00:CAD:total"]] {
        let mut args = vec!["--description", "A statement.", "--doc-type", "Statement"];
        args.extend(amounts);
        home.upload_refused(
            &args,
            "amounts_required",
            r#"doc_type "statement" needs its closing balance"#,
        )
        .await?;
    }
    for label in [
        "balance",
        "Closing Balance",
        "closing_balance",
        "  CLOSING  ",
    ] {
        let amount = format!("2726.46:CAD:{label}");
        home.upload_accepted(&[
            "--description",
            "A statement.",
            "--doc-type",
            "statement",
            "--amount",
            "12.00:CAD:fees",
            "--amount",
            &amount,
        ])
        .await?;
    }
    Ok(())
}

/// Every broken rule is reported, in the server's order and words:
/// the description, then each amount (format, currency, precision), then
/// what the document type needs; the code is the first problem's.
#[tokio::test]
async fn upload_reports_every_problem_in_the_servers_order() -> anyhow::Result<()> {
    let home = home()?;
    for (args, expected) in [
        (
            vec!["--description", " ", "--amount", "12,50:CAD"],
            r#"mc: description_required: description must not be blank; amount "12,50" is not a decimal number like "-12.50""#,
        ),
        (
            vec!["--description", " ", "--amount", "1:dollars"],
            r#"mc: description_required: description must not be blank; currency "dollars" is not an ISO 4217 code like "CAD""#,
        ),
        (
            vec!["--amount", "1:CAD", "--amount", "2,5"],
            r#"mc: description_required: description is required: a short plain-text summary of the file; amount "2,5" is not a decimal number like "-12.50"; currency is required when amount is set"#,
        ),
        (
            vec![
                "--description",
                "A bill.",
                "--doc-type",
                "bill",
                "--amount",
                "1.00001:dollars",
            ],
            r#"mc: invalid_currency: currency "dollars" is not an ISO 4217 code like "CAD"; amount "1.00001" has more than 4 decimal places"#,
        ),
    ] {
        for dry_run in [false, true] {
            let mut all = vec!["upload", home.file.as_str()];
            all.extend_from_slice(&args);
            if dry_run {
                all.push("--dry-run");
            }
            let out = home.mc().run(&all).await?;
            out.assert_code(2).assert_hides(SECRET);
            assert_eq!(
                out.stderr.lines().next(),
                Some(expected),
                "{all:?}: {}",
                out.stderr
            );
        }
    }
    Ok(())
}

/// After the server's line, mc adds hints in its own terms (its flags, not
/// the bot API's JSON fields): the lines after the first one.
async fn upload_hints(home: &Home, args: &[&str]) -> anyhow::Result<String> {
    let mut all = vec!["upload", home.file.as_str()];
    all.extend_from_slice(args);
    let out = home.mc().run(&all).await?;
    out.assert_code(2).assert_hides(SECRET);
    let mut lines = out.stderr.lines();
    let first = lines.next().unwrap_or_default();
    assert!(first.starts_with("mc: "), "{all:?}: {}", out.stderr);
    Ok(lines.collect::<Vec<_>>().join("\n"))
}

#[tokio::test]
async fn upload_hints_name_mcs_own_flags() -> anyhow::Result<()> {
    let home = home()?;
    let long = "x".repeat(2001);
    for (args, needle) in [
        (
            vec![],
            "--description is required: one or two plain sentences saying what the document is",
        ),
        (
            vec![
                "--description",
                "A statement.",
                "--doc-type",
                "statement",
                "--amount",
                "12.00:CAD:total",
            ],
            "a statement needs its closing balance: an --amount labelled balance, \
             e.g. --amount 2726.46:CAD:balance (\"closing balance\" and \"closing\" work too)",
        ),
        (
            vec!["--description", "A note.", "--amount", "12.50"],
            "--amount \"12.50\" has no currency: write AMT:CUR (e.g. 61.20:CAD) or pass --currency",
        ),
        (
            vec!["--description", "A note.", "--amount", "12.50:dollars"],
            "--amount \"12.50:dollars\": currency \"dollars\" is not a 3-letter code like CAD",
        ),
        (
            vec!["--description", "A bill.", "--doc-type", " Bill "],
            "a bill needs at least one --amount, e.g. --amount 42.50:CAD:total",
        ),
        (
            vec!["--description", "An invoice.", "--doc-type", "invoice"],
            "an invoice needs at least one --amount, e.g. --amount 42.50:CAD:total",
        ),
        (
            vec!["--description", " "],
            "--description must not be blank: one or two plain sentences saying what the document is",
        ),
        (
            vec!["--description", &long],
            "--description is 2001 characters long; shorten it to at most 2000",
        ),
        (
            vec!["--description", "A note.", "--amount", "12,50:CAD"],
            "--amount \"12,50:CAD\": AMT must be a decimal number like -12.50",
        ),
        (
            vec!["--description", "A note.", "--amount", "1.00001:CAD:fee"],
            "--amount \"1.00001:CAD:fee\": AMT takes at most 4 decimal places",
        ),
        (
            vec![
                "--description",
                "A note.",
                "--amount",
                "1234567890123456:CAD",
            ],
            "--amount \"1234567890123456:CAD\": AMT takes at most 15 digits before the decimal point",
        ),
    ] {
        let hints = upload_hints(&home, &args).await?;
        assert!(
            hints.contains(needle),
            "{args:?}: {needle:?} not in hints:\n{hints}"
        );
    }
    Ok(())
}

/// One hint per line, in the order of the problems (the description, each
/// --amount, what --doc-type needs), each said once; the exit stays 2.
#[tokio::test]
async fn upload_hints_follow_the_problems_order_once_each() -> anyhow::Result<()> {
    let home = home()?;
    let hints = upload_hints(
        &home,
        &[
            "--doc-type",
            "statement",
            "--amount",
            "2,5",
            "--amount",
            "1:CAD:total",
            "--amount",
            "2,5",
        ],
    )
    .await?;
    assert_eq!(
        hints,
        [
            "  hint: --description is required: one or two plain sentences saying what the document is",
            "  hint: --amount \"2,5\": AMT must be a decimal number like -12.50",
            "  hint: --amount \"2,5\" has no currency: write AMT:CUR (e.g. 61.20:CAD) or pass --currency",
            "  hint: a statement needs its closing balance: an --amount labelled balance, \
             e.g. --amount 2726.46:CAD:balance (\"closing balance\" and \"closing\" work too)",
        ]
        .join("\n")
    );
    Ok(())
}

#[tokio::test]
async fn records_of_money_kinds_need_an_amount_and_a_currency() -> anyhow::Result<()> {
    let home = home()?;
    let record =
        |kind: &str| json!({"kind": kind, "external_id": "x", "occurred_on": "2026-03-01"});
    for kind in [
        "transaction",
        "balance",
        "bill",
        "order",
        "tax_room",
        " balance ",
    ] {
        let out = home.records_add(json!([record(kind)])).await?;
        refused(
            &out,
            "amounts_required",
            &format!("records[0]: kind {:?} needs an \"amount\"", kind.trim()),
            kind,
        );
    }

    let with = |amount: serde_json::Value, currency: serde_json::Value| {
        json!({"kind": "transaction", "external_id": "x", "occurred_on": "2026-03-01",
               "amount": amount, "currency": currency})
    };
    for (record, code, needle) in [
        (
            with(json!("12,50"), json!("CAD")),
            "invalid_amount",
            r#"records[1]: amount "12,50" is not a decimal number"#,
        ),
        (
            with(json!(1.00001), json!("CAD")),
            "invalid_amount",
            r#"records[1]: amount "1.00001" has more than 4 decimal places"#,
        ),
        (
            with(json!("-9.99"), json!("dollars")),
            "invalid_currency",
            r#"records[1]: currency "dollars" is not a 3-letter code like CAD"#,
        ),
        (
            with(json!("-9.99"), json!(" ")),
            "invalid_currency",
            r#"records[1]: an "amount" needs a "currency""#,
        ),
    ] {
        // The first record is fine: the second one is reported.
        let fine = with(json!("-1.00"), json!("cad"));
        let out = home.records_add(json!([fine, record])).await?;
        refused(&out, code, needle, &record.to_string());
    }
    Ok(())
}

/// Records mc does not refuse go to the server (here: a dead port, so
/// exit 4): usage needs no amount, and a record the server refuses for
/// another reason first (an unknown or mis-cased kind, a missing
/// external_id) is left for the server to name.
#[tokio::test]
async fn records_add_leaves_everything_else_to_the_server() -> anyhow::Result<()> {
    let home = home()?;
    for records in [
        json!([{"kind": "usage", "external_id": "u", "occurred_on": "2026-03-01",
                "data": {"kwh": "412.5"}}]),
        json!([{"kind": "Transaction", "external_id": "t", "occurred_on": "2026-03-01"}]),
        json!([{"kind": "salary", "external_id": "t", "occurred_on": "2026-03-01"}]),
        json!([{"kind": "transaction", "external_id": " ", "occurred_on": "2026-03-01"}]),
        json!([{"kind": "transaction", "source": " ", "external_id": "t",
                "occurred_on": "2026-03-01"}]),
        json!([{"kind": "transaction", "external_id": "t", "occurred_on": "2026-03-01",
                "amount": true, "currency": "CAD"}]),
    ] {
        let out = home.records_add(records.clone()).await?;
        out.assert_code(4).assert_hides(SECRET);
        assert!(
            out.stderr.contains("cannot reach the server"),
            "{records}: {}",
            out.stderr
        );
    }
    Ok(())
}

/// The checks come before the configuration: no token or endpoint needed
/// to be told what is wrong.
#[tokio::test]
async fn checks_need_no_configuration() -> anyhow::Result<()> {
    let home = home()?;
    let out = Mc::new(home.dir.path())
        .run([
            "upload",
            home.file.as_str(),
            "--description",
            "A bill.",
            "--doc-type",
            "bill",
        ])
        .await?;
    refused(
        &out,
        "amounts_required",
        "needs at least one amount",
        "upload without config",
    );
    let out = Mc::new(home.dir.path())
        .stdin(r#"[{"kind": "balance", "external_id": "b", "occurred_on": "2026-03-01"}]"#)
        .run(["records", "add"])
        .await?;
    refused(
        &out,
        "amounts_required",
        "records[0]",
        "records add without config",
    );
    Ok(())
}

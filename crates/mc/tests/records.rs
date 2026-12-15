//! `mc records add|list`, `mc accounts list` and `mc report ...` against a
//! real server.

use anyhow::Context;
use serde_json::json;
use sqlx::PgPool;
use test_support::mc::Server;

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn accounts_list_prints_accounts_with_record_counts(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    server
        .add_records(json!([
            {"kind": "transaction", "external_id": "t1", "occurred_on": "2026-03-02",
             "amount": "-12.50", "currency": "CAD", "counterparty": "Example Grocer",
             "account": {"institution": "Example Bank", "name": "Chequing"}},
            {"kind": "transaction", "external_id": "t2", "occurred_on": "2026-03-05",
             "amount": "-40.00", "currency": "CAD", "counterparty": "Example Fuel",
             "account": {"institution": "Example Bank", "name": "Chequing"}}
        ]))
        .await?;

    let out = server.mc(&token).run(["accounts", "list"]).await?;

    out.assert_code(0);
    let body = out.json()?;
    assert_eq!(body["count"], 1);
    assert_eq!(body["accounts"][0]["label"], "Example Bank / Chequing");
    assert_eq!(body["accounts"][0]["records"], 2);
    Ok(())
}

async fn ledger(server: &Server) -> anyhow::Result<()> {
    server
        .add_records(json!([
            {"kind": "transaction", "external_id": "t1", "occurred_on": "2026-03-02",
             "amount": "-12.50", "currency": "CAD", "counterparty": "Example Grocer",
             "account": {"institution": "Example Bank", "name": "Chequing"}},
            {"kind": "transaction", "external_id": "t2", "occurred_on": "2026-03-05",
             "amount": "-40.00", "currency": "CAD", "counterparty": "Example Fuel",
             "account": {"institution": "Example Bank", "name": "Chequing"}},
            {"kind": "transaction", "external_id": "t3", "occurred_on": "2026-04-01",
             "amount": "2500.00", "currency": "CAD", "counterparty": "Example Employer",
             "account": {"institution": "Example Bank", "name": "Chequing"}},
            {"kind": "balance", "external_id": "b1", "occurred_on": "2026-03-31",
             "amount": "1830.12", "currency": "CAD",
             "account": {"institution": "Example Bank", "name": "Chequing"}}
        ]))
        .await?;
    Ok(())
}

fn external_ids(body: &serde_json::Value) -> anyhow::Result<Vec<String>> {
    body["records"]
        .as_array()
        .context("no records array")?
        .iter()
        .map(|r| {
            let id = r["external_id"]
                .as_str()
                .context("record without external_id")?;
            Ok(id.to_owned())
        })
        .collect()
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn records_list_filters_sorts_and_pages(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    ledger(&server).await?;

    let out = server
        .mc(&token)
        .run([
            "records",
            "list",
            "--kind",
            "transaction",
            "--account",
            "chequing",
            "--source",
            "test-bot",
            "--from",
            "2026-03-01",
            "--to",
            "2026-03-31",
            "--min-amount",
            "-50",
            "--max-amount",
            "0",
            "--sort",
            "amount_asc",
            "--limit",
            "1",
        ])
        .await?;
    out.assert_code(0);
    let body = out.json()?;
    assert_eq!(external_ids(&body)?, ["t2"]);
    assert_eq!(body["limit"], 1);

    let out = server
        .mc(&token)
        .run(["records", "list", "--text", "grocer", "--offset", "0"])
        .await?;
    assert_eq!(external_ids(&out.assert_code(0).json()?)?, ["t1"]);

    let out = server
        .mc(&token)
        .run(["records", "list", "--q", "fuel"])
        .await?;
    assert_eq!(external_ids(&out.assert_code(0).json()?)?, ["t2"]);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn records_list_by_document_and_account_id(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server
        .add("march.pdf", b"%PDF-1.4 march", json!({}))
        .await?;
    ledger(&server).await?;
    server
        .add_records(json!([{"kind": "bill", "external_id": "power-03",
            "occurred_on": "2026-03-31", "amount": "61.20", "currency": "CAD",
            "document_id": id}]))
        .await?;

    let out = server
        .mc(&token)
        .run(["records", "list", "--document", &id.to_string()])
        .await?;
    assert_eq!(external_ids(&out.assert_code(0).json()?)?, ["power-03"]);

    let accounts = server.mc(&token).run(["accounts", "list"]).await?.json()?;
    let account = accounts["accounts"][0]["id"].to_string();
    let out = server
        .mc(&token)
        .run([
            "records",
            "list",
            "--account-id",
            &account,
            "--kind",
            "balance",
        ])
        .await?;
    assert_eq!(external_ids(&out.assert_code(0).json()?)?, ["b1"]);
    Ok(())
}

#[tokio::test]
async fn records_list_rejects_bad_values_locally() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    for args in [
        vec!["records", "list", "--kind", "salary"],
        vec!["records", "list", "--sort", "newest"],
        vec!["records", "list", "--limit", "0"],
        vec!["records", "list", "--limit", "501"],
        vec!["records", "list", "--from", "March"],
    ] {
        test_support::mc::Mc::new(home.path())
            .run(&args)
            .await?
            .assert_code(2);
    }
    Ok(())
}

/// The values `mc` offers for `flag`, read from clap's error for a bad one.
async fn offered(args: &[&str], flag: &str) -> anyhow::Result<Vec<String>> {
    let home = tempfile::tempdir()?;
    let mut args = args.to_vec();
    args.extend([flag, "not-a-value"]);
    let out = test_support::mc::Mc::new(home.path()).run(&args).await?;
    out.assert_code(2);
    let list = out
        .stderr
        .split("[possible values: ")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .with_context(|| format!("no possible values: {}", out.stderr))?;
    Ok(list.split(", ").map(str::to_owned).collect())
}

/// The variants serde accepts for `T`, read from its error for a bad one.
fn accepted<T: serde::de::DeserializeOwned + std::fmt::Debug>() -> anyhow::Result<Vec<String>> {
    let Err(error) = serde_json::from_value::<T>(json!("not-a-value")) else {
        anyhow::bail!("\"not-a-value\" was accepted");
    };
    let message = error.to_string();
    let list = message
        .split("expected one of ")
        .nth(1)
        .with_context(|| format!("no list of variants: {message}"))?;
    Ok(list
        .split(", ")
        .map(|v| v.trim().trim_matches('`').to_owned())
        .collect())
}

#[tokio::test]
async fn records_list_offers_exactly_the_servers_kinds_and_sorts() -> anyhow::Result<()> {
    use mission_control::records::{KINDS, RecordSort};

    assert_eq!(offered(&["records", "list"], "--kind").await?, KINDS);
    assert_eq!(
        offered(&["records", "list"], "--sort").await?,
        accepted::<RecordSort>()?
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn list_limits_match_the_servers(db: PgPool) -> anyhow::Result<()> {
    use mission_control::listing::{DEFAULT_LIMIT, MAX_LIMIT};
    let server = Server::start(db).await?;
    let token = server.admin().await?;

    let max = MAX_LIMIT.to_string();
    let over = (MAX_LIMIT + 1).to_string();
    for list in [
        ["records", "list"],
        ["accounts", "list"],
        ["documents", "list"],
    ] {
        let out = server.mc(&token).run(list).await?;
        assert_eq!(out.assert_code(0).json()?["limit"], DEFAULT_LIMIT);
        let out = server
            .mc(&token)
            .run([list[0], list[1], "--limit", &max])
            .await?;
        assert_eq!(out.assert_code(0).json()?["limit"], MAX_LIMIT);
        server
            .mc(&token)
            .run([list[0], list[1], "--limit", &over])
            .await?
            .assert_code(2);
    }
    Ok(())
}

#[tokio::test]
async fn documents_list_offers_exactly_the_servers_sorts() -> anyhow::Result<()> {
    use mission_control::documents::DocumentSort;

    assert_eq!(
        offered(&["documents", "list"], "--sort").await?,
        accepted::<DocumentSort>()?
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn report_spending_totals_money_out_per_counterparty(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    ledger(&server).await?;

    let out = server
        .mc(&token)
        .run([
            "report",
            "spending",
            "--from",
            "2026-03-01",
            "--to",
            "2026-03-31",
            "--limit",
            "1",
        ])
        .await?;

    let body = out.assert_code(0).json()?;
    assert_eq!(body["from"], "2026-03-01");
    assert_eq!(body["counterparties"][0]["counterparty"], "Example Fuel");
    assert_eq!(body["counterparties"][0]["total"], "40.00");
    assert_eq!(body["totals"][0]["total"], "52.50");
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn report_monthly_sums_a_kind_per_month(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    ledger(&server).await?;

    let out = server
        .mc(&token)
        .run([
            "report",
            "monthly",
            "--kind",
            "transaction",
            "--from",
            "2026-01-01",
            "--to",
            "2026-04-30",
        ])
        .await?;

    let body = out.assert_code(0).json()?;
    assert_eq!(body["kind"], "transaction");
    assert_eq!(body["months"][0]["month"], "2026-03");
    assert_eq!(body["months"][0]["total"], "-52.50");
    assert_eq!(body["months"][1]["month"], "2026-04");
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn report_balances_as_of_a_date(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    ledger(&server).await?;

    let out = server
        .mc(&token)
        .run(["report", "balances", "--as-of", "2026-04-01"])
        .await?;
    let body = out.assert_code(0).json()?;
    assert_eq!(body["as_of"], "2026-04-01");
    assert_eq!(body["balances"][0]["amount"], "1830.12");

    let out = server
        .mc(&token)
        .run(["report", "balances", "--as-of", "2026-03-30"])
        .await?;
    assert_eq!(out.assert_code(0).json()?["balances"], json!([]));
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn server_rejections_are_invalid_request_errors(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;

    let out = server
        .mc(&token)
        .run([
            "report",
            "spending",
            "--from",
            "2026-04-01",
            "--to",
            "2026-03-01",
        ])
        .await?;

    out.assert_code(7);
    assert!(out.stderr.contains("invalid_request"), "{}", out.stderr);
    assert!(out.stderr.contains("after"), "{}", out.stderr);
    Ok(())
}

fn batch() -> serde_json::Value {
    json!({"records": [
        {"kind": "transaction", "external_id": "t9", "occurred_on": "2026-03-09",
         "amount": "-9.99", "currency": "CAD", "counterparty": "Example Cafe"}
    ]})
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn records_add_reads_a_file_or_stdin(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let file = server.home.path().join("batch.json");
    std::fs::write(&file, batch().to_string()).unwrap();

    let out = server
        .mc(&token)
        .run(["records", "add", file.to_str().unwrap()])
        .await?;
    let body = out.assert_code(0).json()?;
    assert_eq!(body["records"][0]["external_id"], "t9");
    assert_eq!(body["records"][0]["status"], "inserted");
    assert_eq!(body["records"][0]["source"], "example-bot");

    // Stdin, explicitly and by default; a bare array works too.
    let out = server
        .mc(&token)
        .stdin(batch().to_string())
        .run(["records", "add", "-"])
        .await?;
    assert_eq!(
        out.assert_code(0).json()?["records"][0]["status"],
        "unchanged"
    );
    let out = server
        .mc(&token)
        .stdin(batch()["records"].to_string())
        .run(["records", "add"])
        .await?;
    assert_eq!(
        out.assert_code(0).json()?["records"][0]["status"],
        "unchanged"
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn records_add_errors(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let reader = server
        .token("reader-bot", &[mission_control::tokens::Scope::Read])
        .await?;

    // Malformed JSON and a missing file: local usage errors.
    server
        .mc(&token)
        .stdin("{not json")
        .run(["records", "add"])
        .await?
        .assert_code(2);
    server
        .mc(&token)
        .run(["records", "add", "missing.json"])
        .await?
        .assert_code(2);

    let out = server
        .mc(&token)
        .stdin(
            r#"{"records": [{"kind": "salary", "external_id": "x", "occurred_on": "2026-03-01"}]}"#,
        )
        .run(["records", "add"])
        .await?;
    out.assert_code(7);
    assert!(out.stderr.contains("records[0]"), "{}", out.stderr);

    // A money kind without an amount: mc refuses it itself with the
    // server's code (tests/rules.rs and tests/parity.rs cover the rules).
    let out = server
        .mc(&token)
        .stdin(
            r#"{"records": [{"kind": "balance", "external_id": "b", "occurred_on": "2026-03-01"}]}"#,
        )
        .run(["records", "add"])
        .await?;
    out.assert_code(2);
    assert!(
        out.stderr
            .starts_with(r#"mc: amounts_required: records[0]: kind "balance" needs an "amount""#),
        "{}",
        out.stderr
    );

    server
        .mc(&reader)
        .stdin(batch().to_string())
        .run(["records", "add"])
        .await?
        .assert_code(5);
    Ok(())
}

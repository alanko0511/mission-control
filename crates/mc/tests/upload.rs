//! `mc upload` against a real server, and `--dry-run` without one.

use anyhow::Context;
use mission_control::tokens::Scope;
use serde_json::json;
use sqlx::PgPool;
use test_support::mc::{Mc, Server};

const SECRET: &str = "mc_dry_run_token_that_must_never_be_printed";
/// SHA-256 of `%PDF-1.4 march` (from `sha256sum`).
const MARCH_SHA256: &str = "f9b98f03797fcc03bd25f39e20d5b5223c2f8aa5bff3742d2b83036ab3f47c2b";

fn file(server: &Server, name: &str, bytes: &[u8]) -> anyhow::Result<String> {
    let path = server.home.path().join(name);
    std::fs::write(&path, bytes)?;
    Ok(path.to_str().context("temp path is not UTF-8")?.to_owned())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn upload_sends_the_file_with_its_metadata(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let path = file(&server, "march.pdf", b"%PDF-1.4 march")?;

    let out = server
        .mc(&token)
        .run([
            "upload",
            &path,
            "--description",
            "March 2026 power bill from Example Utility.",
            "--title",
            "March power bill",
            "--doc-type",
            "bill",
            "--doc-date",
            "2026-03-31",
            "--correspondent",
            "Example Utility",
            "--tags",
            "power,house",
            "--tags",
            "utilities",
            "--amount",
            "61.20:cad:due",
            "--amount",
            "5.10:CAD",
            "--amount",
            "-1.00",
            "--currency",
            "CAD",
        ])
        .await?;

    let body = out.assert_code(0).json()?;
    assert_eq!(body["duplicate"], false);
    let document = &body["document"];
    assert_eq!(body["id"], document["id"]);
    assert_eq!(document["original_filename"], "march.pdf");
    assert_eq!(
        document["description"],
        "March 2026 power bill from Example Utility."
    );
    assert_eq!(document["title"], "March power bill");
    assert_eq!(document["doc_type"], "bill");
    assert_eq!(document["doc_date"], "2026-03-31");
    assert_eq!(document["correspondent"], "Example Utility");
    assert_eq!(document["tags"], json!(["power", "house", "utilities"]));
    assert_eq!(
        document["amounts"],
        json!([
            {"label": "due", "amount": "61.20", "currency": "CAD"},
            {"amount": "5.10", "currency": "CAD"},
            {"amount": "-1.00", "currency": "CAD"}
        ])
    );
    assert_eq!(document["source"], "example-bot");

    // The same bytes again: the existing document, flagged.
    let out = server
        .mc(&token)
        .run(["upload", &path, "--description", "Again."])
        .await?;
    let again = out.assert_code(0).json()?;
    assert_eq!(again["duplicate"], true);
    assert_eq!(again["id"], body["id"]);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn upload_server_errors(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let reader = server.token("reader-bot", &[Scope::Read]).await?;
    let small = file(&server, "a.txt", b"hello")?;
    let big = file(
        &server,
        "big.bin",
        &vec![b'x'; test_support::mc::MAX_UPLOAD_BYTES + 1],
    )?;

    server
        .mc(&reader)
        .run(["upload", &small, "--description", "A note."])
        .await?
        .assert_code(5);
    let out = server
        .mc(&token)
        .run(["upload", &big, "--description", "Too big."])
        .await?;
    out.assert_code(7);
    assert!(out.stderr.contains("payload_too_large"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn upload_rejects_bad_input_locally() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("a.pdf");
    std::fs::write(&path, b"%PDF-1.4 a").unwrap();
    let path = path.to_str().unwrap();
    let mc = || {
        Mc::new(home.path())
            .env("MC_ENDPOINT", "http://127.0.0.1:9")
            .env("MC_TOKEN", SECRET)
    };

    for args in [
        vec!["upload", path],
        vec!["upload", path, "--description", "   "],
        vec!["upload", "missing.pdf", "--description", "A file."],
        vec![
            "upload",
            path,
            "--description",
            "A file.",
            "--amount",
            "12,50:CAD",
        ],
        vec![
            "upload",
            path,
            "--description",
            "A file.",
            "--amount",
            "12.50:dollars",
        ],
        vec![
            "upload",
            path,
            "--description",
            "A file.",
            "--amount",
            "12.50",
        ],
        vec![
            "upload",
            path,
            "--description",
            "A file.",
            "--doc-date",
            "31/03/2026",
        ],
    ] {
        let out = mc().run(&args).await?;
        out.assert_code(2).assert_hides(SECRET);
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    Ok(())
}

#[tokio::test]
async fn dry_run_prints_the_request_without_sending_it() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("march.pdf");
    std::fs::write(&path, b"%PDF-1.4 march").unwrap();

    // The endpoint is dead: a request would fail with exit code 4.
    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", "http://127.0.0.1:9")
        .env("MC_TOKEN", SECRET)
        .run([
            "upload",
            path.to_str().unwrap(),
            "--description",
            " March bill. ",
            "--tags",
            "power,house",
            "--amount",
            "61.20:CAD:due",
            "--doc-date",
            "2026-03-31",
            "--dry-run",
        ])
        .await?;

    out.assert_code(0).assert_hides(SECRET);
    let body = out.json()?;
    assert_eq!(body["dry_run"], true);
    assert_eq!(body["method"], "POST");
    assert_eq!(body["path"], "/api/v1/documents");
    assert_eq!(body["file"]["name"], "march.pdf");
    assert_eq!(body["file"]["size_bytes"], 14);
    assert_eq!(body["file"]["sha256"], MARCH_SHA256);
    assert_eq!(body["fields"]["description"], "March bill.");
    assert_eq!(body["fields"]["tags"], "power,house");
    assert_eq!(body["fields"]["doc_date"], "2026-03-31");
    assert_eq!(
        body["fields"]["amounts"],
        json!([{"label": "due", "amount": "61.20", "currency": "CAD"}])
    );
    Ok(())
}

/// mc has no copy of the server's amount rules yet: the server refuses,
/// and mc exits 7 with the server's code and message.
#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn upload_relays_the_servers_rule_errors(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let path = file(&server, "bill.pdf", b"%PDF-1.4 bill")?;
    let described = |extra: &[&'static str]| {
        let mut args = vec!["upload", path.as_str(), "--description", "A power bill."];
        args.extend_from_slice(extra);
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    for (extra, code, message) in [
        (
            vec!["--doc-type", "bill"],
            "amounts_required",
            r#"doc_type "bill" needs at least one amount"#,
        ),
        (
            vec!["--doc-type", "statement", "--amount", "5:CAD:due"],
            "amounts_required",
            r#"doc_type "statement" needs its closing balance"#,
        ),
        (
            vec!["--amount", "1.00001:CAD"],
            "invalid_amount",
            r#"amount "1.00001" has more than 4 decimal places"#,
        ),
    ] {
        let out = server.mc(&token).run(described(&extra)).await?;
        out.assert_code(7).assert_hides(&token);
        assert!(out.stdout.is_empty(), "{}", out.stdout());
        assert!(
            out.stderr.contains(&format!("HTTP 400 {code}: {message}")),
            "{}",
            out.stderr
        );
    }
    Ok(())
}

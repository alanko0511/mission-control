//! Startup wiring (the app `serve` builds from a configuration) and the
//! admin commands run through the real binary: messages and exit codes.

use anyhow::Context;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use mission_control::cli;
use mission_control::config::Config;
use mission_control::http::router;
use mission_control::search::MemoryIndex;
use mission_control::tokens::{self, Scope};
use sqlx::PgPool;
use test_support::{BOUNDARY, DESCRIPTION, multipart};
use tower::ServiceExt;

fn config(originals: &std::path::Path) -> anyhow::Result<Config> {
    let originals = originals
        .to_str()
        .context("temp path is not UTF-8")?
        .to_owned();
    Ok(Config::from_lookup(|key| match key {
        "DATABASE_URL" => Some("postgres://unused.example.com/db".into()),
        "ORIGINALS_DIR" => Some(originals.clone()),
        "MAX_UPLOAD_BYTES" => Some("1000".into()),
        _ => None,
    })?)
}

fn upload(token: &str, bytes: &[u8]) -> anyhow::Result<Request<Body>> {
    Ok(Request::post("/api/documents")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(multipart(
            &[("description", DESCRIPTION)],
            Some(("note.txt", bytes)),
        )))?)
}

#[sqlx::test]
async fn serve_wiring_uses_the_configured_store_and_upload_limit(db: PgPool) -> anyhow::Result<()> {
    let root = tempfile::tempdir().unwrap();
    let originals = root.path().join("not-yet").join("originals");
    let state = cli::app_state(
        &config(&originals)?,
        db.clone(),
        Arc::new(MemoryIndex::default()),
    )
    .await
    .unwrap();
    assert!(originals.is_dir(), "ORIGINALS_DIR is created");

    let token = tokens::create(&db, "wiring-bot", &[Scope::Write])
        .await
        .unwrap();
    let app = router(state);

    let stored = app
        .clone()
        .oneshot(upload(&token, b"hello")?)
        .await
        .unwrap();
    assert_eq!(stored.status(), StatusCode::CREATED);
    let shards: Vec<_> = std::fs::read_dir(&originals)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".tmp")
        .collect();
    assert_eq!(shards.len(), 1, "the original lands in ORIGINALS_DIR");

    let too_big = app.oneshot(upload(&token, &[b'x'; 1001])?).await.unwrap();
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[sqlx::test]
async fn serve_wiring_turns_on_ui_basic_auth(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let originals = root.path().to_str().unwrap().to_owned();
    let config = Config::from_lookup(|key| match key {
        "DATABASE_URL" => Some("postgres://unused.example.com/db".into()),
        "ORIGINALS_DIR" => Some(originals.clone()),
        "UI_BASIC_AUTH_USER" => Some("operator".into()),
        "UI_BASIC_AUTH_PASSWORD" => Some("example-password".into()),
        _ => None,
    })
    .unwrap();
    let state = cli::app_state(&config, db, Arc::new(MemoryIndex::default()))
        .await
        .unwrap();
    let response = router(state)
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

/// Run the real binary against this test's database. Meilisearch points at
/// a closed port, so index updates fail.
async fn run_cli(
    db: &PgPool,
    originals: &std::path::Path,
    args: &[&str],
) -> anyhow::Result<(i32, String, String)> {
    let base = std::env::var("DATABASE_URL").context("DATABASE_URL is set for sqlx tests")?;
    let (server, _) = base
        .rsplit_once('/')
        .context("DATABASE_URL has no database")?;
    let database = db
        .connect_options()
        .get_database()
        .context("test pool has no database")?
        .to_owned();
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_mission-control"))
        .args(args)
        .env_clear()
        .env("DATABASE_URL", format!("{server}/{database}"))
        .env("ORIGINALS_DIR", originals)
        .env("MEILI_URL", "http://127.0.0.1:9")
        .env("RUST_LOG", "warn")
        .output()
        .await?;
    Ok((
        output.status.code().context("killed by a signal")?,
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
    ))
}

#[sqlx::test]
async fn delete_document_of_an_unknown_id_exits_1(db: PgPool) -> anyhow::Result<()> {
    let originals = tempfile::tempdir().unwrap();
    let (code, _, stderr) =
        run_cli(&db, originals.path(), &["delete-document", "--id", "999"]).await?;
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("no document with id 999"), "{stderr}");
    Ok(())
}

async fn ingest_one(db: &PgPool) -> anyhow::Result<(test_support::Harness, i64)> {
    let harness = test_support::Harness::basic(db)?;
    let id = harness
        .ingestor
        .ingest(mission_control::ingest::Upload {
            filename: "bill.pdf".into(),
            bytes: b"%PDF-1.4 bill".to_vec(),
            description: Ok(mission_control::description::Description::parse(
                "A test document.",
            )?),
            metadata: Default::default(),
            origin: mission_control::ingest::Origin::Client,
            source: "test-bot".into(),
            extra: serde_json::Map::new(),
        })
        .await?
        .document_id;
    Ok((harness, id))
}

#[sqlx::test]
async fn delete_document_with_linked_records_exits_3_unless_forced(
    db: PgPool,
) -> anyhow::Result<()> {
    let (harness, id) = ingest_one(&db).await?;
    sqlx::query(
        "INSERT INTO records (kind, source, external_id, occurred_on, document_id)
         VALUES ('bill', 'test-bot', 'b-1', '2026-01-31', $1)",
    )
    .bind(id)
    .execute(&db)
    .await
    .unwrap();
    let id_arg = id.to_string();
    let originals = harness.originals.path();

    let (code, _, stderr) = run_cli(&db, originals, &["delete-document", "--id", &id_arg]).await?;
    assert_eq!(code, 3, "{stderr}");
    assert!(stderr.contains("linked to 1 record(s)"), "{stderr}");
    assert!(stderr.contains("--force"), "{stderr}");

    // Forced: deleted, but Meilisearch is unreachable, so exit 4.
    let (code, stdout, stderr) = run_cli(
        &db,
        originals,
        &["delete-document", "--id", &id_arg, "--force"],
    )
    .await?;
    assert_eq!(code, 4, "{stderr}");
    assert!(
        stdout.contains(&format!("Deleted document {id}.")),
        "{stdout}"
    );
    assert!(stdout.contains("Unlinked 1 record(s)"), "{stdout}");
    assert!(stderr.contains("reindex"), "{stderr}");

    let (code, _, stderr) = run_cli(&db, originals, &["delete-document", "--id", &id_arg]).await?;
    assert_eq!(
        code, 1,
        "a repeated delete reports the unknown id: {stderr}"
    );
    assert!(
        stderr.contains(&format!("no document with id {id}")),
        "{stderr}"
    );
    Ok(())
}

#[sqlx::test]
async fn reextract_runs_the_real_extractor_and_reports(db: PgPool) -> anyhow::Result<()> {
    let harness = test_support::Harness::basic(&db)?;
    let eml = "From: billing@example.com\r\nSubject: Your bill\r\n\r\nAmount due: 61.20\r\n";
    let id = harness
        .ingestor
        .ingest(mission_control::ingest::Upload {
            filename: "bill.eml".into(),
            bytes: eml.as_bytes().to_vec(),
            description: Ok(mission_control::description::Description::parse(
                "A test document.",
            )?),
            metadata: Default::default(),
            origin: mission_control::ingest::Origin::Client,
            source: "test-bot".into(),
            extra: serde_json::Map::new(),
        })
        .await
        .unwrap()
        .document_id;
    let originals = harness.originals.path();

    let (code, _, stderr) = run_cli(&db, originals, &["reextract", "--id", "999"]).await?;
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("no document with id 999"), "{stderr}");

    // Meilisearch is unreachable: Postgres is updated, exit 4.
    let (code, stdout, stderr) =
        run_cli(&db, originals, &["reextract", "--id", &id.to_string()]).await?;
    assert_eq!(code, 4, "{stderr}");
    assert!(
        stdout.contains(&format!(
            "Re-extracted document {id}: message/rfc822, email, succeeded."
        )),
        "{stdout}"
    );
    assert!(stderr.contains("reindex"), "{stderr}");
    let doc = mission_control::documents::get(&db, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.extraction_method, "email");
    assert!(doc.markdown.unwrap().contains("Amount due: 61.20"));

    // Without the original: a clear error, exit 1.
    std::fs::remove_file(harness.ingestor.store().path(&doc.file_ref).unwrap()).unwrap();
    let (code, _, stderr) =
        run_cli(&db, originals, &["reextract", "--id", &id.to_string()]).await?;
    assert_eq!(code, 1, "{stderr}");
    assert!(stderr.contains("is missing from ORIGINALS_DIR"), "{stderr}");
    Ok(())
}

#[test]
fn help_lists_every_command_in_order() {
    use clap::CommandFactory;
    let commands: Vec<String> = cli::Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_owned())
        .collect();
    assert_eq!(
        commands,
        [
            "serve",
            "migrate",
            "reindex",
            "create-token",
            "revoke-token",
            "delete-document",
            "reextract",
            "healthcheck",
        ]
    );
}

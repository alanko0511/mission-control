//! `mc get`, `mc search`, `mc upload`, `mc describe`, `mc download` and
//! `mc documents list` against a real server.

use anyhow::Context;
use serde_json::json;
use sqlx::PgPool;
use test_support::DESCRIPTION;
use test_support::mc::Server;

fn bill() -> serde_json::Value {
    json!({
        "title": "March power bill",
        "correspondent": "Example Utility",
        "doc_type": "bill",
        "doc_date": "2026-03-31",
        "amounts": [{"label": "due", "amount": "61.20", "currency": "CAD"}],
        "tags": ["power"]
    })
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn get_prints_the_document_as_json(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;

    let out = server.mc(&token).run(["get", &id.to_string()]).await?;

    out.assert_code(0);
    let body = out.json()?;
    assert_eq!(body["id"], id);
    assert_eq!(body["title"], "March power bill");
    assert_eq!(body["description"], DESCRIPTION);
    assert_eq!(
        body["url"],
        format!("https://records.example.com/documents/{id}")
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn search_passes_filters_and_prints_hits(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let march = server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;
    let mut april = bill();
    april["doc_date"] = json!("2026-04-30");
    april["title"] = json!("April power bill");
    server.add("april.pdf", b"%PDF-1.4 april", april).await?;

    let out = server
        .mc(&token)
        .run([
            "search",
            "power",
            "--target",
            "documents",
            "--type",
            "bill",
            "--source",
            "test-bot",
            "--from",
            "2026-03-01",
            "--to",
            "2026-03-31",
            "--min-amount",
            "60",
            "--max-amount",
            "70",
            "--limit",
            "5",
        ])
        .await?;

    out.assert_code(0);
    let body = out.json()?;
    let hits = body["documents"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{body}");
    assert_eq!(hits[0]["id"], march);
    assert_eq!(body["records"], json!([]));
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn search_without_a_query_matches_everything(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;

    let out = server.mc(&token).run(["search"]).await?;

    out.assert_code(0);
    assert_eq!(out.json()?["documents"].as_array().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn search_accepts_a_limit_up_to_500(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;

    let out = server.mc(&token).run(["search", "--limit", "500"]).await?;

    out.assert_code(0);
    Ok(())
}

#[tokio::test]
async fn malformed_search_options_are_usage_errors_before_any_request() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    // No endpoint configured: a request would be a config error (3).
    for args in [
        ["search", "--from", "2026/03/01"],
        ["search", "--to", "2026-13-01"],
        ["search", "--target", "everything"],
        ["search", "--limit", "501"],
        ["search", "--limit", "0"],
    ] {
        test_support::mc::Mc::new(home.path())
            .run(args)
            .await?
            .assert_code(2);
    }
    Ok(())
}

fn ids(body: &serde_json::Value) -> anyhow::Result<Vec<i64>> {
    body["documents"]
        .as_array()
        .context("no documents array")?
        .iter()
        .map(|d| d["id"].as_i64().context("document without an id"))
        .collect()
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn documents_list_filters_and_sorts(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let march = server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;
    let mut april = bill();
    april["doc_date"] = json!("2026-04-30");
    april["tags"] = json!(["power", "house"]);
    let april = server.add("april.pdf", b"%PDF-1.4 april", april).await?;
    server
        .add(
            "letter.pdf",
            b"%PDF-1.4 letter",
            json!({"doc_type": "letter"}),
        )
        .await?;

    let out = server
        .mc(&token)
        .run([
            "documents",
            "list",
            "--doc-type",
            "bill",
            "--correspondent",
            "Example Utility",
            "--source",
            "test-bot",
            "--from",
            "2026-03-01",
            "--to",
            "2026-12-31",
            "--sort",
            "doc_date_asc",
        ])
        .await?;
    assert_eq!(ids(&out.assert_code(0).json()?)?, [march, april]);

    for tags in [
        vec!["--tags", "power,house"],
        vec!["--tags", "power", "--tags", "house"],
    ] {
        let mut args = vec!["documents", "list"];
        args.extend(tags);
        let out = server.mc(&token).run(&args).await?;
        assert_eq!(ids(&out.assert_code(0).json()?)?, [april]);
    }
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn describe_replaces_the_description(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;

    let out = server
        .mc(&token)
        .run(["describe", &id.to_string(), "  March 2026 power bill.  "])
        .await?;

    let body = out.assert_code(0).json()?;
    assert_eq!(body["id"], id);
    assert_eq!(body["description"], "March 2026 power bill.");
    let out = server.mc(&token).run(["get", &id.to_string()]).await?;
    assert_eq!(out.json()?["description"], "March 2026 power bill.");
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn describe_errors(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let reader = server
        .token("reader-bot", &[mission_control::tokens::Scope::Read])
        .await?;
    let token = server.admin().await?;
    let id = server.add("march.pdf", b"%PDF-1.4 march", bill()).await?;

    // Blank: rejected locally, before any request (the endpoint is dead).
    test_support::mc::Mc::new(server.home.path())
        .env("MC_ENDPOINT", "http://127.0.0.1:9")
        .env("MC_TOKEN", &token)
        .run(["describe", &id.to_string(), " \n "])
        .await?
        .assert_code(2);
    server
        .mc(&token)
        .run(["describe", "999", "Something."])
        .await?
        .assert_code(6);
    server
        .mc(&reader)
        .run(["describe", &id.to_string(), "Something."])
        .await?
        .assert_code(5);
    Ok(())
}

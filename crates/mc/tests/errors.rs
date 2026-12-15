//! Failures map to distinct exit codes, relay the server's error code and
//! message on stderr, and never print the token.

use mission_control::tokens::Scope;
use serde_json::json;
use sqlx::PgPool;
use test_support::mc::{Mc, Server};

const SECRET: &str = "mc_secret_token_value_that_must_never_be_printed";

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn unknown_document_is_not_found(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;

    let out = server.mc(&token).run(["get", "999"]).await?;

    out.assert_code(6).assert_hides(&token);
    assert!(out.stdout.is_empty());
    assert!(out.stderr.contains("not_found"), "{}", out.stderr);
    assert!(
        out.stderr.contains("document 999 not found"),
        "{}",
        out.stderr
    );
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn bad_token_is_an_auth_error_and_is_not_printed(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;

    let out = server.mc(SECRET).run(["get", "1"]).await?;

    out.assert_code(5).assert_hides(SECRET);
    assert!(out.stderr.contains("unauthorized"), "{}", out.stderr);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn token_without_the_scope_is_an_auth_error(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let writer = server.token("writer-bot", &[Scope::Write]).await?;
    server.add("a.pdf", b"%PDF-1.4 a", json!({})).await?;

    let out = server.mc(&writer).run(["get", "1"]).await?;

    out.assert_code(5).assert_hides(&writer);
    assert!(out.stderr.contains("forbidden"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn unreachable_server_is_a_network_error() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    // Bind and drop a listener so the port is very likely closed.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", format!("http://127.0.0.1:{port}"))
        .env("MC_TOKEN", SECRET)
        .run(["get", "1"])
        .await?;

    out.assert_code(4).assert_hides(SECRET);
    Ok(())
}

#[tokio::test]
async fn malformed_endpoint_is_a_config_error() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", "mc.example.com")
        .env("MC_TOKEN", SECRET)
        .run(["get", "1"])
        .await?;

    out.assert_code(3).assert_hides(SECRET);
    assert!(out.stderr.contains("http"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn missing_endpoint_and_token_are_config_errors() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();

    let out = Mc::new(home.path())
        .env("MC_TOKEN", SECRET)
        .run(["get", "1"])
        .await?;
    out.assert_code(3).assert_hides(SECRET);
    assert!(out.stderr.contains("MC_ENDPOINT"), "{}", out.stderr);

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", "https://mc.example.com")
        .run(["get", "1"])
        .await?;
    out.assert_code(3);
    assert!(out.stderr.contains("MC_TOKEN"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn server_failures_exit_8_and_relay_the_error() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    let url = test_support::mc::fake_server(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json",
        br#"{"error": {"code": "internal", "message": "internal error"}}"#,
    )
    .await?;

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", &url)
        .env("MC_TOKEN", SECRET)
        .run(["accounts", "list"])
        .await?;

    out.assert_code(8).assert_hides(SECRET);
    assert!(
        out.stderr.contains("HTTP 500 internal: internal error"),
        "{}",
        out.stderr
    );
    Ok(())
}

#[tokio::test]
async fn an_error_without_the_json_shape_still_gets_its_exit_code() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    let url =
        test_support::mc::fake_server("HTTP/1.1 502 Bad Gateway", b"<html>bad gateway</html>")
            .await?;

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", &url)
        .env("MC_TOKEN", SECRET)
        .run(["accounts", "list"])
        .await?;

    out.assert_code(8);
    assert!(out.stderr.contains("HTTP 502"), "{}", out.stderr);
    Ok(())
}

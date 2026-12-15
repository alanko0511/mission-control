//! Where `mc` finds its endpoint and token: `--endpoint` / `--token-file`,
//! then `MC_ENDPOINT` / `MC_TOKEN` / `MC_TOKEN_FILE`, then the config file
//! (`$MC_CONFIG`, else `$XDG_CONFIG_HOME/mc/config.toml`, else
//! `~/.config/mc/config.toml`). Each case is checked by whether a real
//! server accepts the request.

use anyhow::Context;
use std::path::Path;

use sqlx::PgPool;
use test_support::mc::{Mc, Server};

const BAD_TOKEN: &str = "mc_wrong_token_that_must_never_be_printed";
/// Nothing listens here (port 9 is discard, closed on test machines).
const DEAD_ENDPOINT: &str = "http://127.0.0.1:9";

fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(path.parent().context("path has no parent")?)?;
    std::fs::write(path, text)?;
    Ok(())
}

fn config_toml(endpoint: &str, token: &str) -> String {
    format!("endpoint = \"{endpoint}\"\ntoken = \"{token}\"\n")
}

/// `mc` with no configuration but this server's home directory.
fn bare(server: &Server) -> Mc {
    Mc::new(server.home.path())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn config_file_under_xdg_config_home(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(
        &home.join(".config/mc/config.toml"),
        &config_toml(&server.url, &token),
    )?;

    bare(&server)
        .run(["accounts", "list"])
        .await?
        .assert_code(0);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn config_file_under_home_without_xdg(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(
        &home.join(".config/mc/config.toml"),
        &config_toml(&server.url, &token),
    )?;

    bare(&server)
        .env_remove("XDG_CONFIG_HOME")
        .run(["accounts", "list"])
        .await?
        .assert_code(0);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn mc_config_replaces_the_default_location(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(
        &home.join(".config/mc/config.toml"),
        &config_toml(DEAD_ENDPOINT, BAD_TOKEN),
    )?;
    write(&home.join("other.toml"), &config_toml(&server.url, &token))?;

    bare(&server)
        .env("MC_CONFIG", home.join("other.toml"))
        .run(["accounts", "list"])
        .await?
        .assert_code(0);

    let out = bare(&server)
        .env("MC_CONFIG", home.join("missing.toml"))
        .run(["accounts", "list"])
        .await?;
    out.assert_code(3).assert_hides(BAD_TOKEN);
    assert!(out.stderr.contains("missing.toml"), "{}", out.stderr);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn env_beats_the_config_file_and_flags_beat_env(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(
        &home.join(".config/mc/config.toml"),
        &config_toml(DEAD_ENDPOINT, BAD_TOKEN),
    )?;
    write(&home.join("token"), &format!("  {token}\n"))?;

    bare(&server)
        .env("MC_ENDPOINT", &server.url)
        .env("MC_TOKEN", &token)
        .run(["accounts", "list"])
        .await?
        .assert_code(0);

    bare(&server)
        .env("MC_ENDPOINT", DEAD_ENDPOINT)
        .env("MC_TOKEN", BAD_TOKEN)
        .run([
            "--endpoint",
            &server.url,
            "--token-file",
            home.join("token").to_str().unwrap(),
            "accounts",
            "list",
        ])
        .await?
        .assert_code(0);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn token_file_is_trimmed_and_mc_token_wins_over_it(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(&home.join("good"), &format!("{token}\n"))?;
    write(&home.join("bad"), BAD_TOKEN)?;

    let mc = || bare(&server).env("MC_ENDPOINT", &server.url);
    mc().env("MC_TOKEN_FILE", home.join("good"))
        .run(["accounts", "list"])
        .await?
        .assert_code(0);
    mc().env("MC_TOKEN", &token)
        .env("MC_TOKEN_FILE", home.join("bad"))
        .run(["accounts", "list"])
        .await?
        .assert_code(0);
    mc().env("MC_TOKEN", BAD_TOKEN)
        .env("MC_TOKEN_FILE", home.join("good"))
        .run(["accounts", "list"])
        .await?
        .assert_code(5)
        .assert_hides(BAD_TOKEN);
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn config_token_file_is_relative_to_the_config_file(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;
    let home = server.home.path();
    write(&home.join(".config/mc/token"), &token)?;
    write(
        &home.join(".config/mc/config.toml"),
        &format!("endpoint = \"{}\"\ntoken_file = \"token\"\n", server.url),
    )?;

    bare(&server)
        .run(["accounts", "list"])
        .await?
        .assert_code(0);
    Ok(())
}

#[tokio::test]
async fn unreadable_token_file_is_a_config_error() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", "https://mc.example.com")
        .env("MC_TOKEN_FILE", home.path().join("nope"))
        .run(["accounts", "list"])
        .await?;

    out.assert_code(3);
    assert!(out.stderr.contains("nope"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn malformed_config_file_is_a_config_error_without_its_content() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".config/mc/config.toml"),
        &format!("endpoint = \"https://mc.example.com\"\ntoken = \"{BAD_TOKEN}\n"),
    )?;

    let out = Mc::new(home.path()).run(["accounts", "list"]).await?;

    out.assert_code(3).assert_hides(BAD_TOKEN);
    assert!(out.stderr.contains("config.toml"), "{}", out.stderr);
    Ok(())
}

#[tokio::test]
async fn there_is_no_token_flag() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();

    let out = Mc::new(home.path())
        .run(["--token", BAD_TOKEN, "accounts", "list"])
        .await?;

    out.assert_code(2);
    Ok(())
}

//! Output format flags that apply to every command.

use sqlx::PgPool;
use test_support::mc::Server;

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn output_is_pretty_by_default_and_one_line_with_compact(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    let token = server.admin().await?;

    let pretty = server.mc(&token).run(["accounts", "list"]).await?;
    pretty.assert_code(0);
    assert!(
        pretty.stdout().starts_with("{\n  \""),
        "pretty-printed: {}",
        pretty.stdout()
    );

    for args in [
        ["--compact", "accounts", "list"],
        ["accounts", "list", "--compact"],
    ] {
        let compact = server.mc(&token).run(args).await?;
        compact.assert_code(0);
        assert_eq!(
            compact.stdout(),
            "{\"accounts\":[],\"count\":0,\"limit\":50,\"offset\":0}\n",
            "{args:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn compact_also_applies_to_dry_run_output() -> anyhow::Result<()> {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("bill.pdf"), b"%PDF-1.4 test").unwrap();

    let out = test_support::mc::Mc::new(home.path())
        .run([
            "--compact",
            "upload",
            "bill.pdf",
            "--description",
            "A test bill.",
            "--dry-run",
        ])
        .await?;

    out.assert_code(0);
    let stdout = out.stdout();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert_eq!(out.json()?["dry_run"], true);
    Ok(())
}

//! `mc whoami`: which bot the configured token belongs to, and its scopes.

use mission_control::tokens::Scope;
use serde_json::json;
use sqlx::PgPool;
use test_support::mc::Server;

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn whoami_prints_the_token_name_and_scope_but_never_the_token(
    db: PgPool,
) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    for (name, scopes, scope) in [
        ("reader-bot", vec![Scope::Read], "read"),
        ("writer-bot", vec![Scope::Write], "write"),
        ("example-bot", vec![Scope::Read, Scope::Write], "read/write"),
    ] {
        let token = server.token(name, &scopes).await?;

        let out = server.mc(&token).run(["whoami"]).await?;

        out.assert_code(0).assert_hides(&token);
        assert_eq!(
            out.json()?,
            json!({"name": name, "scope": scope, "scopes": scope.split('/').collect::<Vec<_>>()})
        );
    }
    Ok(())
}

#[sqlx::test(migrator = "mission_control::db::MIGRATOR")]
async fn whoami_with_an_unknown_token_is_an_auth_error(db: PgPool) -> anyhow::Result<()> {
    let server = Server::start(db).await?;
    // A well-formed token nobody holds, built here so the hygiene check
    // (mc-token) has no token-shaped literal to flag.
    let token = format!("mc_{}", "0".repeat(64));

    let out = server.mc(&token).run(["whoami"]).await?;

    out.assert_code(5).assert_hides(&token);
    Ok(())
}

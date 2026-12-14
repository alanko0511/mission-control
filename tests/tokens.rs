//! Token creation against a real Postgres.

use mission_control::tokens::{self, CreateTokenError, Scope};
use sqlx::PgPool;

#[sqlx::test]
async fn create_stores_only_the_hash(pool: PgPool) {
    let token = tokens::create(
        &pool,
        "finance-bot",
        &[Scope::Write, Scope::Read, Scope::Read],
    )
    .await
    .unwrap();

    let (hash, scopes): (String, Vec<String>) =
        sqlx::query_as("SELECT token_hash, scopes FROM api_tokens WHERE name = 'finance-bot'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(hash, tokens::hash(&token));
    assert_eq!(scopes, ["read", "write"]);

    let plaintext_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM api_tokens WHERE token_hash = $1 OR name = $1")
            .bind(&token)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(plaintext_rows, 0);
}

#[sqlx::test]
async fn one_active_token_per_name(pool: PgPool) {
    tokens::create(&pool, "shopping-bot", &[Scope::Read])
        .await
        .unwrap();

    let again = tokens::create(&pool, "shopping-bot", &[Scope::Read]).await;
    assert!(matches!(again, Err(CreateTokenError::NameTaken(name)) if name == "shopping-bot"));

    sqlx::query("UPDATE api_tokens SET revoked_at = now() WHERE name = 'shopping-bot'")
        .execute(&pool)
        .await
        .unwrap();
    tokens::create(&pool, "shopping-bot", &[Scope::Read])
        .await
        .expect("a revoked token frees the name");
}

#[sqlx::test]
async fn create_rejects_empty_names_and_scopes(pool: PgPool) {
    assert!(matches!(
        tokens::create(&pool, "  ", &[Scope::Read]).await,
        Err(CreateTokenError::EmptyName)
    ));
    assert!(matches!(
        tokens::create(&pool, "bot", &[]).await,
        Err(CreateTokenError::NoScopes)
    ));
}

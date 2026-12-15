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

#[sqlx::test]
async fn verify_returns_the_bot_and_records_use(pool: PgPool) {
    let token = tokens::create(&pool, "finance-bot", &[Scope::Read, Scope::Write])
        .await
        .unwrap();

    let bot = tokens::verify(&pool, &token).await.unwrap().expect("valid");
    assert_eq!(bot.name, "finance-bot");
    assert_eq!(bot.scopes, [Scope::Read, Scope::Write]);
    assert!(bot.has(Scope::Write));

    let last_used: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE id = $1")
            .bind(bot.token_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(last_used.is_some());

    assert_eq!(
        tokens::verify(&pool, &tokens::generate().unwrap())
            .await
            .unwrap(),
        None
    );
    assert_eq!(tokens::verify(&pool, "garbage").await.unwrap(), None);
}

#[sqlx::test]
async fn revoked_tokens_stop_working(pool: PgPool) {
    let token = tokens::create(&pool, "old-bot", &[Scope::Read])
        .await
        .unwrap();
    assert!(tokens::revoke(&pool, "old-bot").await.unwrap());
    assert!(
        !tokens::revoke(&pool, "old-bot").await.unwrap(),
        "nothing left to revoke"
    );
    assert_eq!(tokens::verify(&pool, &token).await.unwrap(), None);
}

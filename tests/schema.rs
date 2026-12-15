//! Schema constraints, checked against a real Postgres.
//!
//! `#[sqlx::test]` creates a throwaway database per test (from DATABASE_URL)
//! and applies `migrations/` before the test body runs.

use mission_control::db;
use sqlx::PgPool;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The name of the constraint `result` violated, if it failed on one.
fn violated<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> anyhow::Result<String> {
    match result {
        Err(sqlx::Error::Database(e)) => Ok(e.constraint().unwrap_or("<none>").to_owned()),
        other => anyhow::bail!("expected a constraint violation, got {other:?}"),
    }
}

async fn insert_document(pool: &PgPool, sha256: &str, file_ref: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO documents (sha256, file_ref, mime, original_filename, size_bytes)
         VALUES ($1, $2, 'application/pdf', 'statement.pdf', 1234)
         RETURNING id",
    )
    .bind(sha256)
    .bind(file_ref)
    .fetch_one(pool)
    .await
}

async fn insert_record(pool: &PgPool, source: &str, external_id: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO records (kind, source, external_id, occurred_on, amount, currency)
         VALUES ('transaction', $1, $2, DATE '2026-01-15', -12.34, 'CAD')
         RETURNING id",
    )
    .bind(source)
    .bind(external_id)
    .fetch_one(pool)
    .await
}

#[sqlx::test]
async fn migrations_create_every_table_and_rerun_cleanly(pool: PgPool) {
    db::migrate(&pool)
        .await
        .expect("re-running migrations is a no-op");

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = current_schema() AND table_name NOT LIKE '\\_sqlx%'
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "accounts",
            "api_tokens",
            "documents",
            "ingestion_jobs",
            "people",
            "records"
        ]
    );
}

#[sqlx::test]
async fn documents_are_unique_by_sha256(pool: PgPool) -> anyhow::Result<()> {
    insert_document(&pool, SHA_A, "aa/aaaa.pdf").await.unwrap();
    insert_document(&pool, SHA_B, "bb/bbbb.pdf").await.unwrap();

    let duplicate = insert_document(&pool, SHA_A, "elsewhere/aaaa.pdf").await;
    assert_eq!(violated(duplicate)?, "documents_sha256_key");
    Ok(())
}

#[sqlx::test]
async fn documents_reject_malformed_hashes_and_absolute_paths(pool: PgPool) -> anyhow::Result<()> {
    let uppercase = insert_document(&pool, &SHA_A.to_uppercase(), "aa/a.pdf").await;
    assert_eq!(violated(uppercase)?, "documents_sha256_check");

    let short = insert_document(&pool, "abc123", "aa/a.pdf").await;
    assert_eq!(violated(short)?, "documents_sha256_check");

    let absolute = insert_document(&pool, SHA_A, "/srv/originals/a.pdf").await;
    assert_eq!(violated(absolute)?, "documents_file_ref_check");
    Ok(())
}

#[sqlx::test]
async fn records_are_unique_per_source_and_external_id(pool: PgPool) -> anyhow::Result<()> {
    insert_record(&pool, "bank-importer", "tx-1").await.unwrap();
    // Same external id from another source is a different record.
    insert_record(&pool, "card-importer", "tx-1").await.unwrap();

    let duplicate = insert_record(&pool, "bank-importer", "tx-1").await;
    assert_eq!(violated(duplicate)?, "records_source_external_id_key");
    Ok(())
}

#[sqlx::test]
async fn records_upsert_on_source_and_external_id_is_idempotent(pool: PgPool) {
    let upsert = "INSERT INTO records (kind, source, external_id, occurred_on, amount, currency, description)
                  VALUES ('bill', 'utility-bot', 'inv-42', DATE '2026-02-01', $1, 'CAD', $2)
                  ON CONFLICT (source, external_id)
                  DO UPDATE SET amount = EXCLUDED.amount, description = EXCLUDED.description
                  RETURNING id";
    let first: i64 = sqlx::query_scalar(upsert)
        .bind(80.0_f64)
        .bind("first")
        .fetch_one(&pool)
        .await
        .unwrap();
    let second: i64 = sqlx::query_scalar(upsert)
        .bind(85.5_f64)
        .bind("corrected")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(first, second);

    let (count, description): (i64, String) =
        sqlx::query_as("SELECT count(*) OVER (), description FROM records")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((count, description.as_str()), (1, "corrected"));
}

#[sqlx::test]
async fn record_amounts_need_a_currency(pool: PgPool) -> anyhow::Result<()> {
    let result = sqlx::query(
        "INSERT INTO records (kind, source, external_id, occurred_on, amount)
         VALUES ('transaction', 'bank-importer', 'tx-9', DATE '2026-01-01', 10)",
    )
    .execute(&pool)
    .await;
    assert_eq!(violated(result)?, "records_amount_has_currency");
    Ok(())
}

#[sqlx::test]
async fn updated_at_moves_on_update(pool: PgPool) {
    let id = insert_document(&pool, SHA_A, "aa/aaaa.pdf").await.unwrap();
    let (created, updated): (bool, bool) = sqlx::query_as(
        "UPDATE documents SET title = 'Statement'
         WHERE id = $1
         RETURNING created_at = now(), updated_at = now()",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    // INSERT and UPDATE run in separate transactions, so only the trigger
    // can make updated_at equal the UPDATE's now().
    assert!(!created);
    assert!(updated);
}

#[sqlx::test]
async fn record_periods_are_optional_and_ordered(pool: PgPool) -> anyhow::Result<()> {
    let insert = |start: &'static str, end: &'static str, id: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO records (kind, source, external_id, occurred_on, period_start, period_end)
                 VALUES ('usage', 'utility-bot', $3, DATE '2026-03-01', $1::date, $2::date)",
            )
            .bind(start)
            .bind(end)
            .bind(id)
            .execute(&pool)
            .await
        }
    };
    insert("2026-02-01", "2026-02-28", "feb").await.unwrap();
    insert("2026-03-01", "2026-03-01", "one-day").await.unwrap();
    assert_eq!(
        violated(insert("2026-03-31", "2026-03-01", "backwards").await)?,
        "records_period_order"
    );
    Ok(())
}

/// The migration before `documents.description` existed.
const BEFORE_DESCRIPTION: i64 = 20261213000006;

#[sqlx::test(migrations = false)]
async fn the_description_migration_keeps_existing_documents_without_one(pool: PgPool) {
    db::MIGRATOR
        .run_to(BEFORE_DESCRIPTION, &pool)
        .await
        .unwrap();
    let id = insert_document(&pool, SHA_A, "aa/aaaa.pdf").await.unwrap();

    db::migrate(&pool).await.unwrap();

    // No backfill and no placeholder: the old row simply has none.
    let description: Option<String> =
        sqlx::query_scalar("SELECT description FROM documents WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(description, None);
}

#[sqlx::test]
async fn a_stored_description_is_non_blank_and_at_most_2000_characters(
    pool: PgPool,
) -> anyhow::Result<()> {
    let id = insert_document(&pool, SHA_A, "aa/aaaa.pdf").await.unwrap();
    let set = |value: String| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE documents SET description = $2 WHERE id = $1")
                .bind(id)
                .bind(value)
                .execute(&pool)
                .await
        }
    };

    set("Monthly power bill.".into()).await.unwrap();
    // 2000 two-byte characters: the limit is in characters, not bytes.
    set("é".repeat(2000)).await.unwrap();

    for bad in [String::new(), " \n\t ".into(), "é".repeat(2001)] {
        assert_eq!(violated(set(bad).await)?, "documents_description_check");
    }
    Ok(())
}

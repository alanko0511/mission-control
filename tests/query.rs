//! The read-only SQL service behind the MCP `query` tool.

use std::time::Duration;

use mission_control::query::{self, QueryError, Sandbox};
use serde_json::json;
use sqlx::PgPool;

const LIMITS: Sandbox = Sandbox {
    timeout: Duration::from_secs(5),
    max_rows: 3,
    max_bytes: 64 * 1024,
    role: None,
};

#[sqlx::test]
async fn select_returns_json_rows_in_column_order(db: PgPool) {
    let result = query::run(
        &db,
        "SELECT 2 AS b, 'x' AS a, 1.50::numeric AS amount, DATE '2026-01-31' AS day, NULL AS nothing",
        &LIMITS,
    )
    .await
    .unwrap();

    assert_eq!(
        serde_json::to_string(&result.rows[0]).unwrap(),
        r#"{"b":2,"a":"x","amount":1.5,"day":"2026-01-31","nothing":null}"#
    );
    assert_eq!(result.row_count, 1);
    assert!(!result.truncated);
}

#[sqlx::test]
async fn rows_are_capped(db: PgPool) {
    let result = query::run(&db, "SELECT n FROM generate_series(1, 10) AS n;", &LIMITS)
        .await
        .unwrap();
    assert_eq!(json!(result.rows), json!([{"n": 1}, {"n": 2}, {"n": 3}]));
    assert_eq!(result.row_count, 3);
    assert!(result.truncated);
}

#[sqlx::test]
async fn sql_errors_are_reported(db: PgPool) {
    let error = query::run(&db, "SELECT * FROM no_such_table", &LIMITS)
        .await
        .unwrap_err();
    assert!(
        matches!(error, QueryError::Rejected(ref m) if m.contains("no_such_table")),
        "{error:?}"
    );
}

fn rejected(result: Result<query::QueryResult, QueryError>) -> String {
    match result {
        Err(QueryError::Rejected(message)) => message,
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[sqlx::test]
async fn nothing_can_be_written(db: PgPool) {
    sqlx::raw_sql("CREATE TABLE notes (id int); INSERT INTO notes VALUES (1)")
        .execute(&db)
        .await
        .unwrap();
    let attempts = [
        "INSERT INTO notes VALUES (2)",
        "insert into notes values (2)",
        "UPDATE notes SET id = 3",
        "DELETE FROM notes",
        "TRUNCATE notes",
        "DROP TABLE notes",
        "CREATE TABLE more_notes (id int)",
        "ALTER TABLE notes ADD COLUMN x int",
        "GRANT ALL ON notes TO PUBLIC",
        "SET TRANSACTION READ WRITE",
        "COPY notes TO STDOUT",
        "DO $$ BEGIN DELETE FROM notes; END $$",
        "WITH gone AS (DELETE FROM notes RETURNING *) SELECT * FROM gone",
        "SELECT 1; DELETE FROM notes",
        "SELECT 1 ; ; DROP TABLE notes;",
        "SELECT * FROM notes FOR UPDATE",
        "/* hidden */ DELETE FROM notes",
        "-- comment\nDELETE FROM notes",
        "(DELETE FROM notes)",
    ];
    for sql in attempts {
        let message = rejected(query::run(&db, sql, &LIMITS).await);
        assert!(!message.is_empty(), "{sql}");
    }

    let rows: Vec<i32> = sqlx::query_scalar("SELECT id FROM notes")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(rows, [1], "the table is untouched");
}

#[sqlx::test]
async fn rejections_explain_themselves(db: PgPool) {
    let only_one = rejected(query::run(&db, "SELECT 1; SELECT 2", &LIMITS).await);
    assert_eq!(only_one, "only one statement is allowed");
    let select_only = rejected(query::run(&db, "DELETE FROM records", &LIMITS).await);
    assert_eq!(
        select_only,
        "only read-only SELECT, WITH, VALUES or TABLE statements are allowed"
    );
    let read_only = rejected(
        query::run(
            &db,
            "WITH gone AS (DELETE FROM records RETURNING id) SELECT * FROM gone",
            &LIMITS,
        )
        .await,
    );
    assert!(read_only.contains("data-modifying"), "{read_only}");
    // Semicolons inside literals, identifiers and comments are fine.
    let fine = query::run(
        &db,
        "SELECT ';' AS \"a;b\", $x$;$x$ AS c -- ;\n /* ; */ ;",
        &LIMITS,
    )
    .await
    .unwrap();
    assert_eq!(json!(fine.rows), json!([{"a;b": ";", "c": ";"}]));
}

#[sqlx::test]
async fn slow_statements_time_out(db: PgPool) {
    let limits = Sandbox {
        timeout: Duration::from_millis(200),
        ..LIMITS
    };
    let message = rejected(query::run(&db, "SELECT pg_sleep(5)", &limits).await);
    assert!(message.contains("statement timeout"), "{message}");
}

#[sqlx::test]
async fn sequences_cannot_advance(db: PgPool) {
    let message = rejected(query::run(&db, "SELECT nextval('records_id_seq')", &LIMITS).await);
    assert!(message.contains("read-only"), "{message}");
}

async fn seed_transactions(db: &PgPool) {
    let tx = |id: &str, on: &str, amount: &str, currency: &str, counterparty: &str| {
        serde_json::from_value(json!({
            "kind": "transaction", "external_id": id, "occurred_on": on,
            "amount": amount, "currency": currency, "counterparty": counterparty,
            "account": {"institution": "Example Bank", "name": "Chequing"},
        }))
        .unwrap()
    };
    let balance = |id: &str, on: &str, amount: &str| {
        serde_json::from_value(json!({
            "kind": "balance", "external_id": id, "occurred_on": on,
            "amount": amount, "currency": "CAD",
            "account": {"institution": "Example Bank", "name": "Chequing"},
        }))
        .unwrap()
    };
    let index = mission_control::search::MemoryIndex::default();
    mission_control::records::upsert(
        db,
        &index,
        "bank-bot",
        vec![
            tx("1", "2026-01-05", "-4.50", "CAD", "Example Cafe"),
            tx("2", "2026-01-20", "-5.25", "CAD", "Example Cafe"),
            tx("3", "2026-01-21", "-80.00", "CAD", "Example Grocer"),
            tx("4", "2026-01-25", "2500.00", "CAD", "Employer Inc"),
            tx("5", "2026-02-02", "-9.99", "CAD", "Example Cafe"),
            tx("6", "2026-01-07", "-12.00", "USD", "Example Cafe"),
            balance("b1", "2026-01-31", "1200.00"),
            balance("b2", "2026-02-28", "1100.00"),
        ],
    )
    .await
    .unwrap();
}

#[sqlx::test]
async fn spending_by_counterparty_sums_outflows_in_a_period(db: PgPool) {
    seed_transactions(&db).await;
    let preset = serde_json::from_value(json!({
        "name": "spending_by_counterparty", "from": "2026-01-01", "to": "2026-01-31"
    }))
    .unwrap();

    let result = query::preset(&db, &preset, &LIMITS).await.unwrap();

    assert_eq!(
        json!(result.rows),
        json!([
            {"counterparty": "Example Grocer", "currency": "CAD", "spent": "80.00", "transactions": 1},
            {"counterparty": "Example Cafe", "currency": "USD", "spent": "12.00", "transactions": 1},
            {"counterparty": "Example Cafe", "currency": "CAD", "spent": "9.75", "transactions": 2},
        ])
    );
}

#[sqlx::test]
async fn monthly_totals_and_latest_balances(db: PgPool) {
    seed_transactions(&db).await;
    let monthly = serde_json::from_value(json!({
        "name": "monthly_totals", "kind": "transaction", "from": "2026-01-01", "to": "2026-12-31"
    }))
    .unwrap();
    let result = query::preset(&db, &monthly, &LIMITS).await.unwrap();
    assert_eq!(
        json!(result.rows),
        json!([
            {"month": "2026-01", "currency": "CAD", "total": "2410.25", "records": 4},
            {"month": "2026-01", "currency": "USD", "total": "-12.00", "records": 1},
            {"month": "2026-02", "currency": "CAD", "total": "-9.99", "records": 1},
        ])
    );

    let balances =
        serde_json::from_value(json!({"name": "latest_balances", "as_of": "2026-02-15"})).unwrap();
    let result = query::preset(&db, &balances, &LIMITS).await.unwrap();
    assert_eq!(
        json!(result.rows),
        json!([{"account": "Example Bank / Chequing", "occurred_on": "2026-01-31",
                "amount": "1200.00", "currency": "CAD"}])
    );
}

#[sqlx::test]
async fn large_results_are_cut_by_size(db: PgPool) {
    let limits = Sandbox {
        max_rows: 100,
        max_bytes: 1000,
        ..LIMITS
    };
    let result = query::run(
        &db,
        "SELECT repeat('x', 300) AS text FROM generate_series(1, 10)",
        &limits,
    )
    .await
    .unwrap();
    assert_eq!(
        result.row_count, 3,
        "three ~312-byte rows fit in 1000 bytes"
    );
    assert!(result.truncated);
}

#[sqlx::test]
async fn queries_can_run_as_a_restricted_role(db: PgPool) {
    let role = format!("mc_query_test_{}", std::process::id());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE ROLE {role} NOLOGIN; GRANT SELECT ON records TO {role};"
    )))
    .execute(&db)
    .await
    .unwrap();
    let sandbox = Sandbox {
        role: Some(role.clone()),
        ..LIMITS
    };

    let who = query::run(&db, "SELECT current_user AS who", &sandbox).await;
    let tokens = query::run(&db, "SELECT * FROM api_tokens", &sandbox).await;
    let records = query::run(&db, "SELECT count(*) AS n FROM records", &sandbox).await;

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP OWNED BY {role}; DROP ROLE {role};"
    )))
    .execute(&db)
    .await
    .unwrap();
    assert_eq!(json!(who.unwrap().rows), json!([{ "who": role }]));
    let message = rejected(tokens);
    assert!(message.contains("permission denied"), "{message}");
    assert_eq!(json!(records.unwrap().rows), json!([{"n": 0}]));
}

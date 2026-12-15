//! The records service (`add_records`) against a real Postgres with an
//! in-memory search index.

use mission_control::records::{self, NewRecord, Status};
use mission_control::search::MemoryIndex;
use serde_json::json;
use sqlx::PgPool;

fn record(value: serde_json::Value) -> anyhow::Result<NewRecord> {
    Ok(serde_json::from_value(value)?)
}

fn coffee() -> anyhow::Result<NewRecord> {
    record(json!({
        "kind": "transaction",
        "external_id": "tx-1",
        "occurred_on": "2026-03-02",
        "amount": "-4.50",
        "currency": "cad",
        "counterparty": "Example Cafe",
        "description": "coffee",
    }))
}

#[sqlx::test]
async fn new_records_are_inserted_and_indexed(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();

    let saved = records::upsert(&db, &index, "bank-bot", vec![coffee()?])
        .await
        .unwrap();

    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].status, Status::Inserted);
    assert_eq!(saved[0].source, "bank-bot");
    assert_eq!(saved[0].external_id, "tx-1");
    let (amount, currency): (String, String) =
        sqlx::query_as("SELECT amount::text, currency FROM records WHERE id = $1")
            .bind(saved[0].id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((amount.as_str(), currency.as_str()), ("-4.5000", "CAD"));
    let indexed = index.records();
    assert_eq!(indexed.len(), 1);
    assert_eq!(indexed[0].counterparty.as_deref(), Some("Example Cafe"));
    assert_eq!(indexed[0].amount, Some(-4.5));
    Ok(())
}

#[sqlx::test]
async fn resending_is_idempotent_and_changes_update_in_place(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();
    let first = records::upsert(&db, &index, "bank-bot", vec![coffee()?])
        .await
        .unwrap();

    let again = records::upsert(&db, &index, "bank-bot", vec![coffee()?])
        .await
        .unwrap();
    assert_eq!(again[0].status, Status::Unchanged);
    assert_eq!(again[0].id, first[0].id);

    let mut corrected = coffee()?;
    corrected.description = Some("coffee and a muffin".into());
    let updated = records::upsert(&db, &index, "bank-bot", vec![corrected])
        .await
        .unwrap();
    assert_eq!(updated[0].status, Status::Updated);
    assert_eq!(updated[0].id, first[0].id);

    // The same external_id from another source is another record.
    let other = records::upsert(&db, &index, "card-bot", vec![coffee()?])
        .await
        .unwrap();
    assert_eq!(other[0].status, Status::Inserted);
    assert_ne!(other[0].id, first[0].id);

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let indexed = index.records();
    assert_eq!(indexed.len(), 2);
    assert_eq!(
        indexed[0].description.as_deref(),
        Some("coffee and a muffin")
    );
    Ok(())
}

#[sqlx::test]
async fn an_invalid_record_rejects_the_whole_batch(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();
    let cases = [
        (json!({"kind": "gift"}), "kind"),
        (json!({"amount": "12,50"}), "amount"),
        (json!({"amount": 3, "currency": null}), "currency"),
        (json!({"currency": "dollars"}), "currency"),
        (json!({"external_id": "  "}), "external_id"),
        (json!({"source": ""}), "source"),
        (
            json!({"period_start": "2026-02-01", "period_end": "2026-01-01"}),
            "period",
        ),
    ];
    for (patch, field) in cases {
        let mut bad = json!({
            "kind": "transaction", "external_id": "bad", "occurred_on": "2026-03-01",
            "amount": "1", "currency": "CAD"
        });
        for (key, value) in patch.as_object().unwrap() {
            bad[key] = value.clone();
        }
        let result = records::upsert(&db, &index, "bot", vec![coffee()?, record(bad)?]).await;
        match result {
            Err(error) if error.code().is_some() => {
                let message = error.to_string();
                assert!(message.starts_with("records[1]"), "{message}");
                assert!(message.contains(field), "{field}: {message}");
            }
            other => panic!("{patch}: expected a client error, got {other:?}"),
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0, "nothing from a rejected batch is stored");
    assert!(index.records().is_empty());
    Ok(())
}

#[sqlx::test]
async fn records_link_accounts_documents_and_carry_data(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();
    let document_id: i64 = sqlx::query_scalar(
        "INSERT INTO documents (sha256, file_ref, mime, original_filename, size_bytes)
         VALUES (repeat('a', 64), 'aa/bill.pdf', 'application/pdf', 'bill.pdf', 1) RETURNING id",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    let bill = |external_id: &str| {
        record(json!({
            "kind": "bill", "external_id": external_id, "occurred_on": "2026-03-15",
            "period_start": "2026-02-01", "period_end": "2026-02-28",
            "amount": 81.2, "currency": "CAD",
            "account": {"institution": "Example Power", "name": "Home"},
            "document_id": document_id,
            "data": {"kwh": "412.5"},
        }))
    };

    let saved = records::upsert(&db, &index, "home-bot", vec![bill("b-1")?, bill("b-2")?])
        .await
        .unwrap();
    assert_eq!(saved.len(), 2);
    let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(accounts, 1, "the account is created once and reused");
    let indexed = index.records();
    assert_eq!(indexed[0].account.as_deref(), Some("Example Power / Home"));
    assert_eq!(indexed[0].document_id, Some(document_id));
    assert_eq!(indexed[0].data, json!({"kwh": "412.5"}));
    assert_eq!(indexed[0].amount, Some(81.2));
    assert_eq!(indexed[0].period_end.as_deref(), Some("2026-02-28"));

    // An unknown document rolls the whole batch back.
    let mut dangling = bill("b-3")?;
    dangling.document_id = Some(999_999);
    let result = records::upsert(&db, &index, "home-bot", vec![bill("b-4")?, dangling]).await;
    match result {
        Err(records::RecordsError::Invalid(message)) => {
            assert!(message.contains("document 999999"), "{message}")
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);
    Ok(())
}

#[sqlx::test]
async fn batches_are_capped(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();
    let too_many: Vec<NewRecord> = (0..=records::MAX_BATCH)
        .map(|i| {
            let mut record = coffee()?;
            record.external_id = format!("tx-{i}");
            Ok(record)
        })
        .collect::<anyhow::Result<_>>()?;
    let result = records::upsert(&db, &index, "bot", too_many).await;
    assert!(
        matches!(&result, Err(records::RecordsError::Invalid(m)) if m.contains("at most")),
        "{result:?}"
    );
    let empty = records::upsert(&db, &index, "bot", Vec::new())
        .await
        .unwrap();
    assert!(empty.is_empty());
    Ok(())
}

/// Kinds about money need an amount and a currency; `usage` does not.
/// Amounts must fit `numeric(19, 4)` exactly. The batch stays
/// all-or-nothing and the message names the record.
#[sqlx::test]
async fn money_kinds_need_an_amount_that_fits(db: PgPool) -> anyhow::Result<()> {
    let index = MemoryIndex::default();
    let base = |kind: &str| json!({"kind": kind, "external_id": "r", "occurred_on": "2026-03-01"});
    let mut cases = Vec::new();
    for kind in ["transaction", "balance", "bill", "order", "tax_room"] {
        cases.push((
            base(kind),
            "amounts_required",
            format!("records[1]: amount is required for kind {kind:?}"),
        ));
    }
    let with = |amount: serde_json::Value, currency: serde_json::Value| {
        let mut record = base("transaction");
        record["amount"] = amount;
        record["currency"] = currency;
        record
    };
    cases.push((
        with(json!("1.00001"), json!("CAD")),
        "invalid_amount",
        r#"records[1]: amount "1.00001" has more than 4 decimal places"#.into(),
    ));
    cases.push((
        with(json!(0.00001), json!("CAD")),
        "invalid_amount",
        r#"records[1]: amount "0.00001" has more than 4 decimal places"#.into(),
    ));
    cases.push((
        with(json!("1234567890123456.5"), json!("CAD")),
        "invalid_amount",
        r#"records[1]: amount "1234567890123456.5" has more than 15 digits before the decimal point"#
            .into(),
    ));
    cases.push((
        with(json!(12345678901234567_u64), json!("CAD")),
        "invalid_amount",
        r#"records[1]: amount "12345678901234567" has more than 15 digits before the decimal point"#
            .into(),
    ));
    cases.push((
        with(json!("1.00"), json!(null)),
        "invalid_currency",
        "records[1]: currency is required when amount is set".into(),
    ));
    cases.push((
        with(json!("1.00"), json!("C4D")),
        "invalid_currency",
        r#"records[1]: currency "C4D" is not an ISO 4217 code like "CAD""#.into(),
    ));
    for (bad, code, message) in cases {
        let result = records::upsert(&db, &index, "bot", vec![coffee()?, record(bad)?]).await;
        let error = result.unwrap_err();
        assert_eq!(error.to_string(), message);
        assert_eq!(error.code().map(|c| c.as_str()), Some(code), "{message}");
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM records")
            .fetch_one(&db)
            .await?,
        0,
        "nothing from a rejected batch is stored"
    );

    let usage = record(base("usage"))?;
    let saved = records::upsert(&db, &index, "bot", vec![usage]).await?;
    assert_eq!(saved[0].status, Status::Inserted);
    Ok(())
}

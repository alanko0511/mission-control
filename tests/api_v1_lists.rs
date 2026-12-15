//! The read-only list and report endpoints under `/api/v1` (records,
//! accounts, documents, spending, monthly, balances) through the router.

use anyhow::Context;
use axum::http::StatusCode;
use mission_control::ingest::Metadata;
use serde_json::{Value, json};
use sqlx::PgPool;
use test_support::api::Api;

fn record(kind: &str, external_id: &str, date: &str, amount: &str) -> Value {
    json!({
        "kind": kind, "external_id": external_id, "occurred_on": date,
        "amount": amount, "currency": "CAD"
    })
}

/// Records of `body` by `external_id`, in order.
fn ids(body: &Value, list: &str) -> anyhow::Result<Vec<String>> {
    body[list]
        .as_array()
        .with_context(|| format!("no {list}: {body}"))?
        .iter()
        .map(|r| {
            let id = r["external_id"].as_str().context("no external_id")?;
            Ok(id.to_owned())
        })
        .collect()
}

#[sqlx::test]
async fn records_lists_every_field_newest_first(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let document = api
        .add("feb.pdf", b"%PDF-1.4 feb", Metadata::default())
        .await?;
    api.add_records(json!([
        record("transaction", "tx-old", "2026-01-05", "-4.5"),
        {
            "kind": "transaction", "external_id": "tx-new", "occurred_on": "2026-02-10",
            "period_start": "2026-02-01", "period_end": "2026-02-28",
            "amount": "-12.3456", "currency": "CAD", "counterparty": "Example Cafe",
            "description": "coffee", "document_id": document,
            "account": {"institution": "Example Bank", "name": "Chequing"},
            "data": {"category": "food"}
        }
    ]))
    .await?;

    let reply = api.get(Some(&token), "/api/v1/records").await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(ids(&body, "records")?, ["tx-new", "tx-old"]);
    assert_eq!(body["count"], 2);
    assert_eq!(body["limit"], 50);
    assert_eq!(body["offset"], 0);
    let newest = &body["records"][0];
    assert!(newest["id"].is_i64());
    assert_eq!(newest["kind"], "transaction");
    assert_eq!(newest["source"], "test-bot");
    assert_eq!(newest["occurred_on"], "2026-02-10");
    assert_eq!(newest["period_start"], "2026-02-01");
    assert_eq!(newest["period_end"], "2026-02-28");
    assert_eq!(newest["amount"], "-12.3456", "exact decimal string");
    assert_eq!(newest["currency"], "CAD");
    assert!(newest["account_id"].is_i64());
    assert_eq!(newest["account"], "Example Bank / Chequing");
    assert_eq!(newest["document_id"], document);
    assert_eq!(newest["counterparty"], "Example Cafe");
    assert_eq!(newest["description"], "coffee");
    assert_eq!(newest["data"], json!({"category": "food"}));
    assert!(newest["created_at"].is_string());
    assert_eq!(
        body["records"][1]["amount"], "-4.50",
        "two decimals at least"
    );
    assert_eq!(body["records"][1]["account"], Value::Null);
    Ok(())
}

/// tx-cafe (Feb, bank), tx-shop (Mar, card, other source), bal-feb, bill-mar
/// (linked to a document). Returns the document id.
async fn some_records(api: &Api) -> anyhow::Result<i64> {
    let document = api
        .add("march.pdf", b"%PDF-1.4 march", Metadata::default())
        .await?;
    api.add_records(json!([
        {
            "kind": "transaction", "external_id": "tx-cafe", "occurred_on": "2026-02-10",
            "amount": "-4.50", "currency": "CAD", "counterparty": "Example Cafe",
            "description": "Morning coffee",
            "account": {"institution": "Example Bank", "name": "Chequing"}
        },
        {
            "kind": "transaction", "source": "card-importer", "external_id": "tx-shop",
            "occurred_on": "2026-03-02", "amount": "-120.00", "currency": "CAD",
            "counterparty": "Example Hardware", "description": "Paint and brushes",
            "account": {"institution": "Example Card", "name": "Visa"}
        },
        {
            "kind": "balance", "external_id": "bal-feb", "occurred_on": "2026-02-28",
            "amount": "1520.75", "currency": "CAD",
            "account": {"institution": "Example Bank", "name": "Chequing"}
        },
        {
            "kind": "bill", "external_id": "bill-mar", "occurred_on": "2026-03-31",
            "amount": "61.20", "currency": "CAD", "counterparty": "Example Utility",
            "document_id": document
        }
    ]))
    .await?;
    Ok(document)
}

async fn record_ids(api: &Api, token: &str, query: &str) -> anyhow::Result<Vec<String>> {
    let reply = api
        .get(Some(token), &format!("/api/v1/records?{query}"))
        .await?;
    assert_eq!(reply.status, StatusCode::OK, "{query}: {}", reply.json()?);
    ids(&reply.json()?, "records")
}

#[sqlx::test]
async fn records_filter_by_kind_source_document_and_dates(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let document = some_records(&api).await?;

    for (query, expected) in [
        ("kind=transaction", vec!["tx-shop", "tx-cafe"]),
        ("source=card-importer", vec!["tx-shop"]),
        (&format!("document_id={document}"), vec!["bill-mar"]),
        ("from=2026-02-28", vec!["bill-mar", "tx-shop", "bal-feb"]),
        ("to=2026-02-28", vec!["bal-feb", "tx-cafe"]),
        ("from=2026-02-28&to=2026-03-02", vec!["tx-shop", "bal-feb"]),
        (
            "kind=transaction&from=2026-03-01&source=card-importer",
            vec!["tx-shop"],
        ),
        ("kind=order", vec![]),
    ] {
        assert_eq!(record_ids(&api, &token, query).await?, expected, "{query}");
    }
    Ok(())
}

#[sqlx::test]
async fn records_filter_by_text_account_and_amount(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_records(&api).await?;
    let accounts = api
        .get(Some(&token), "/api/v1/records?account=example+card")
        .await?
        .json()?;
    let card_id = accounts["records"][0]["account_id"].as_i64().unwrap();

    for (query, expected) in [
        ("q=CAFE", vec!["tx-cafe"]),
        ("q=paint", vec!["tx-shop"]),
        ("q=example", vec!["bill-mar", "tx-shop", "tx-cafe"]),
        ("q=100%25", vec![]),
        ("account=bank+%2F+chequing", vec!["bal-feb", "tx-cafe"]),
        ("account=visa", vec!["tx-shop"]),
        (&format!("account_id={card_id}"), vec!["tx-shop"]),
        ("min_amount=0", vec!["bill-mar", "bal-feb"]),
        ("max_amount=-4.50", vec!["tx-shop", "tx-cafe"]),
        (
            "min_amount=-100&max_amount=100",
            vec!["bill-mar", "tx-cafe"],
        ),
        ("q=example&account=bank&max_amount=0", vec!["tx-cafe"]),
    ] {
        assert_eq!(record_ids(&api, &token, query).await?, expected, "{query}");
    }
    Ok(())
}

#[sqlx::test]
async fn records_sort_and_page(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_records(&api).await?;
    // `usage` is the one kind that may have no amount.
    api.add_records(json!([{
        "kind": "usage", "external_id": "usage-none", "occurred_on": "2026-01-01"
    }]))
    .await?;

    for (query, expected) in [
        (
            "sort=date_desc",
            vec!["bill-mar", "tx-shop", "bal-feb", "tx-cafe", "usage-none"],
        ),
        (
            "sort=date_asc",
            vec!["usage-none", "tx-cafe", "bal-feb", "tx-shop", "bill-mar"],
        ),
        (
            "sort=amount_desc",
            vec!["bal-feb", "bill-mar", "tx-cafe", "tx-shop", "usage-none"],
        ),
        (
            "sort=amount_asc",
            vec!["tx-shop", "tx-cafe", "bill-mar", "bal-feb", "usage-none"],
        ),
        ("sort=date_asc&limit=2", vec!["usage-none", "tx-cafe"]),
        ("sort=date_asc&limit=2&offset=2", vec!["bal-feb", "tx-shop"]),
        ("sort=date_asc&limit=2&offset=4", vec!["bill-mar"]),
        ("offset=9", vec![]),
    ] {
        assert_eq!(record_ids(&api, &token, query).await?, expected, "{query}");
    }

    let page = api
        .get(Some(&token), "/api/v1/records?limit=500&offset=4")
        .await?
        .json()?;
    assert_eq!(
        (&page["count"], &page["limit"], &page["offset"]),
        (&json!(1), &json!(500), &json!(4))
    );
    Ok(())
}

/// Asserts `path` answers 400 `invalid_request`; returns the message.
async fn rejected(api: &Api, token: &str, path: &str) -> anyhow::Result<String> {
    let reply = api.get(Some(token), path).await?;
    assert_eq!(
        reply.status,
        StatusCode::BAD_REQUEST,
        "{path}: {}",
        reply.json()?
    );
    assert_eq!(reply.error_code()?, "invalid_request", "{path}");
    let message = reply.json()?["error"]["message"]
        .as_str()
        .map(str::to_owned);
    message.context("no error.message")
}

#[sqlx::test]
async fn records_reject_bad_parameters_with_a_clear_message(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    for (query, mentions) in [
        ("from=2026-13-01", "from"),
        ("to=yesterday", "to"),
        ("sort=newest", "date_desc"),
        ("sort=occurred_on%3B+DROP+TABLE+records", "sort"),
        ("limit=501", "500"),
        ("limit=0", "limit"),
        ("limit=lots", "limit"),
        ("offset=-1", "offset"),
        ("kind=spaceship", "transaction"),
        ("min_amount=12,50", "min_amount"),
        ("max_amount=1e9", "max_amount"),
        ("document_id=x", "document_id"),
        ("from=2026-03-01&to=2026-02-01", "from"),
        ("sql=select+1", "sql"),
    ] {
        let message = rejected(&api, &token, &format!("/api/v1/records?{query}")).await?;
        assert!(message.contains(mentions), "{query}: {message}");
    }
    Ok(())
}

/// Every list and report endpoint, for the checks they share.
const READ_PATHS: [&str; 6] = [
    "/api/v1/records",
    "/api/v1/accounts",
    "/api/v1/documents",
    "/api/v1/reports/spending",
    "/api/v1/reports/monthly",
    "/api/v1/reports/balances",
];

#[sqlx::test]
async fn lists_and_reports_need_a_valid_token_with_read_scope(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let reader = api.reader().await?;
    let writer = api.writer().await?;
    for path in READ_PATHS {
        for token in [None, Some("mc_not_a_real_token")] {
            let reply = api.get(token, path).await?;
            assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(reply.error_code()?, "unauthorized", "{path}");
        }
        let reply = api.get(Some(&reader), path).await?;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.json()?);
        let reply = api.get(Some(&writer), path).await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(reply.error_code()?, "forbidden", "{path}");
        let reply = api
            .send_json("DELETE", Some(&reader), path, &json!({}))
            .await?;
        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
    Ok(())
}

/// `x'; DROP TABLE records; --`, URL-encoded.
const HOSTILE: &str = "x%27%3B+DROP+TABLE+records%3B+--";

#[sqlx::test]
async fn records_treat_a_hostile_filter_value_as_data(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_records(&api).await?;
    api.add_records(json!([{
        "kind": "transaction", "external_id": "tx-odd", "occurred_on": "2026-01-02",
        "amount": "-1.00", "currency": "CAD", "counterparty": "x'; DROP TABLE records; --"
    }]))
    .await?;

    for name in ["q", "source", "account"] {
        let query = format!("{name}={HOSTILE}");
        let expected: Vec<&str> = if name == "q" { vec!["tx-odd"] } else { vec![] };
        assert_eq!(record_ids(&api, &token, &query).await?, expected, "{query}");
    }
    assert_eq!(record_ids(&api, &token, "").await?.len(), 5, "table intact");
    Ok(())
}

#[sqlx::test]
async fn accounts_lists_every_account_with_record_stats(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.reader().await?;
    some_records(&api).await?;
    // An account no record uses yet (e.g. set up by the operator).
    sqlx::query(
        "INSERT INTO accounts (institution, name, kind, currency)
         VALUES ('Example Broker', 'TFSA', 'brokerage', 'CAD')",
    )
    .execute(&db)
    .await
    .unwrap();

    let reply = api.get(Some(&token), "/api/v1/accounts").await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    let labels: Vec<&str> = body["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        labels,
        [
            "Example Bank / Chequing",
            "Example Broker / TFSA",
            "Example Card / Visa"
        ]
    );
    assert_eq!((&body["count"], &body["limit"]), (&json!(3), &json!(50)));
    let bank = &body["accounts"][0];
    assert!(bank["id"].is_i64());
    assert_eq!(bank["institution"], "Example Bank");
    assert_eq!(bank["name"], "Chequing");
    assert_eq!(bank["records"], 2);
    assert_eq!(bank["first_record_on"], "2026-02-10");
    assert_eq!(bank["last_record_on"], "2026-02-28");
    let broker = &body["accounts"][1];
    assert_eq!(broker["kind"], "brokerage");
    assert_eq!(broker["currency"], "CAD");
    assert_eq!(broker["owner"], Value::Null);
    assert_eq!(broker["records"], 0);
    assert_eq!(broker["first_record_on"], Value::Null);

    let bank_records = api
        .get(
            Some(&token),
            &format!("/api/v1/records?account_id={}", bank["id"]),
        )
        .await?
        .json()?;
    assert_eq!(ids(&bank_records, "records")?, ["bal-feb", "tx-cafe"]);

    let second = api
        .get(Some(&token), "/api/v1/accounts?limit=1&offset=1")
        .await?
        .json()?;
    assert_eq!(second["accounts"][0]["label"], "Example Broker / TFSA");
    rejected(&api, &token, "/api/v1/accounts?limit=501").await?;
    rejected(&api, &token, "/api/v1/accounts?sort=name").await?;
    Ok(())
}

fn metadata(value: Value) -> anyhow::Result<Metadata> {
    Ok(serde_json::from_value(value)?)
}

/// Four documents, uploaded in this order: jan-bill, feb-bill (tagged
/// power+home), statement (other source), undated note. Returns their ids.
async fn some_documents(api: &Api) -> anyhow::Result<Vec<i64>> {
    let mut ids = Vec::new();
    for (name, meta) in [
        (
            "jan-bill.pdf",
            json!({"title": "January power", "doc_type": "bill", "doc_date": "2026-01-31",
                   "correspondent": "Example Utility", "tags": ["power"],
                   "amounts": [{"label": "due", "amount": "58.40", "currency": "CAD"}]}),
        ),
        (
            "feb-bill.pdf",
            json!({"title": "February power", "doc_type": "bill", "doc_date": "2026-02-28",
                   "correspondent": "Example Utility", "tags": ["power", "home"],
                   "amounts": [{"label": "due", "amount": "61.20", "currency": "CAD"}]}),
        ),
        (
            "statement.pdf",
            json!({"doc_type": "statement", "doc_date": "2026-02-15",
                   "correspondent": "Example Bank", "tags": ["home"],
                   "amounts": [{"label": "balance", "amount": "1200.00", "currency": "CAD"}]}),
        ),
        ("note.txt", json!({"doc_type": "note"})),
    ] {
        ids.push(api.add(name, name.as_bytes(), metadata(meta)?).await?);
    }
    sqlx::query(
        "UPDATE documents SET source = 'scanner' WHERE original_filename = 'statement.pdf'",
    )
    .execute(&api.db)
    .await?;
    Ok(ids)
}

fn filenames(body: &Value) -> anyhow::Result<Vec<String>> {
    body["documents"]
        .as_array()
        .with_context(|| format!("no documents: {body}"))?
        .iter()
        .map(|d| {
            let name = d["original_filename"]
                .as_str()
                .context("no original_filename")?;
            Ok(name.to_owned())
        })
        .collect()
}

async fn document_names(api: &Api, token: &str, query: &str) -> anyhow::Result<Vec<String>> {
    let reply = api
        .get(Some(token), &format!("/api/v1/documents?{query}"))
        .await?;
    assert_eq!(reply.status, StatusCode::OK, "{query}: {}", reply.json()?);
    filenames(&reply.json()?)
}

#[sqlx::test]
async fn documents_lists_metadata_and_page_url_newest_document_date_first(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let ids = some_documents(&api).await?;

    let reply = api.get(Some(&token), "/api/v1/documents").await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(
        filenames(&body)?,
        ["feb-bill.pdf", "statement.pdf", "jan-bill.pdf", "note.txt"]
    );
    assert_eq!((&body["count"], &body["limit"]), (&json!(4), &json!(50)));
    let feb = &body["documents"][0];
    assert_eq!(feb["id"], ids[1]);
    assert_eq!(feb["title"], "February power");
    assert_eq!(feb["description"], test_support::DESCRIPTION);
    assert_eq!(feb["doc_type"], "bill");
    assert_eq!(feb["doc_date"], "2026-02-28");
    assert_eq!(feb["correspondent"], "Example Utility");
    assert_eq!(feb["tags"], json!(["power", "home"]));
    assert_eq!(feb["source"], "test-bot");
    assert_eq!(feb["mime"], "application/pdf");
    assert_eq!(feb["size_bytes"], 12);
    assert_eq!(feb["extraction_status"], "succeeded");
    assert!(feb["created_at"].is_string());
    assert_eq!(
        feb["url"],
        format!("https://records.example.com/documents/{}", ids[1])
    );
    assert!(feb.get("markdown").is_none(), "no full text in lists");
    assert!(feb.get("file_ref").is_none());
    Ok(())
}

#[sqlx::test]
async fn documents_filter_and_sort(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_documents(&api).await?;

    for (query, expected) in [
        ("doc_type=bill", vec!["feb-bill.pdf", "jan-bill.pdf"]),
        ("correspondent=Example+Bank", vec!["statement.pdf"]),
        ("tags=home", vec!["feb-bill.pdf", "statement.pdf"]),
        ("tags=power,+home", vec!["feb-bill.pdf"]),
        ("tags=home,garden", vec![]),
        ("source=scanner", vec!["statement.pdf"]),
        ("from=2026-02-01", vec!["feb-bill.pdf", "statement.pdf"]),
        ("to=2026-02-15", vec!["statement.pdf", "jan-bill.pdf"]),
        ("from=2026-02-01&to=2026-02-20", vec!["statement.pdf"]),
        (
            "doc_type=bill&tags=home&from=2026-01-01",
            vec!["feb-bill.pdf"],
        ),
        (
            "sort=doc_date_desc",
            vec!["feb-bill.pdf", "statement.pdf", "jan-bill.pdf", "note.txt"],
        ),
        (
            "sort=doc_date_asc",
            vec!["jan-bill.pdf", "statement.pdf", "feb-bill.pdf", "note.txt"],
        ),
        (
            "sort=created_desc",
            vec!["note.txt", "statement.pdf", "feb-bill.pdf", "jan-bill.pdf"],
        ),
        (
            "sort=created_asc",
            vec!["jan-bill.pdf", "feb-bill.pdf", "statement.pdf", "note.txt"],
        ),
        (
            "sort=created_asc&limit=2&offset=1",
            vec!["feb-bill.pdf", "statement.pdf"],
        ),
    ] {
        assert_eq!(
            document_names(&api, &token, query).await?,
            expected,
            "{query}"
        );
    }
    Ok(())
}

#[sqlx::test]
async fn documents_correspondent_is_a_case_insensitive_partial_match(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    for (name, correspondent) in [
        ("phone.pdf", "Example Telecom Canada"),
        ("percent.pdf", "100% Example"),
        ("thousand.pdf", "1000 Example"),
        ("underscore.pdf", "a_b Example"),
        ("letter.pdf", "axb Example"),
        ("backslash.pdf", "C:\\Example"),
        ("plain.pdf", "C:Example"),
    ] {
        api.add(
            name,
            name.as_bytes(),
            metadata(json!({"correspondent": correspondent}))?,
        )
        .await?;
    }

    for (correspondent, expected) in [
        ("telecom", vec!["phone.pdf"]),
        ("EXAMPLE TELECOM CANADA", vec!["phone.pdf"]),
        ("Example Telecom Canada Inc", vec![]),
        ("100%", vec!["percent.pdf"]),
        ("%", vec!["percent.pdf"]),
        ("a_b", vec!["underscore.pdf"]),
        ("_", vec!["underscore.pdf"]),
        ("C:\\", vec!["backslash.pdf"]),
    ] {
        let query = serde_urlencoded::to_string([
            ("correspondent", correspondent),
            ("sort", "created_asc"),
        ])
        .unwrap();
        assert_eq!(
            document_names(&api, &token, &query).await?,
            expected,
            "{correspondent:?}"
        );
    }
    Ok(())
}

#[sqlx::test]
async fn documents_reject_bad_parameters_and_treat_hostile_values_as_data(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_documents(&api).await?;
    for (query, mentions) in [
        ("from=31-01-2026", "from"),
        ("sort=title", "doc_date_desc"),
        ("limit=501", "500"),
        ("from=2026-03-01&to=2026-02-01", "from"),
        ("q=power", "q"),
    ] {
        let message = rejected(&api, &token, &format!("/api/v1/documents?{query}")).await?;
        assert!(message.contains(mentions), "{query}: {message}");
    }
    for name in ["doc_type", "correspondent", "tags", "source", "owner"] {
        let query = format!("{name}={HOSTILE}");
        assert!(
            document_names(&api, &token, &query).await?.is_empty(),
            "{query}"
        );
    }
    assert_eq!(
        document_names(&api, &token, "").await?.len(),
        4,
        "table intact"
    );
    Ok(())
}

fn spend(external_id: &str, date: &str, amount: &str, currency: &str, counterparty: &str) -> Value {
    json!({
        "kind": "transaction", "external_id": external_id, "occurred_on": date,
        "amount": amount, "currency": currency, "counterparty": counterparty
    })
}

/// Spending in Feb and Mar 2026, plus things that are not spending.
async fn some_spending(api: &Api) -> anyhow::Result<()> {
    api.add_records(json!([
        spend("c1", "2026-02-03", "-4.50", "CAD", "Example Cafe"),
        spend("c2", "2026-02-17", "-5.25", "CAD", "Example Cafe"),
        spend("g1", "2026-02-20", "-80", "CAD", "Example Grocer"),
        spend("h1", "2026-03-02", "-120.00", "CAD", "Example Hardware"),
        spend("u1", "2026-02-11", "-9.99", "USD", "Example Streaming"),
        spend("pay", "2026-02-25", "2500.00", "CAD", "Example Employer"),
        record("bill", "bill-feb", "2026-02-28", "-61.20"),
        record("balance", "bal-feb", "2026-02-28", "-300.00"),
    ]))
    .await?;
    Ok(())
}

#[sqlx::test]
async fn spending_totals_money_out_per_counterparty_and_currency(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_spending(&api).await?;

    let reply = api
        .get(
            Some(&token),
            "/api/v1/reports/spending?from=2026-02-01&to=2026-02-28",
        )
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(body["from"], "2026-02-01");
    assert_eq!(body["to"], "2026-02-28");
    assert_eq!(
        body["counterparties"],
        json!([
            {"counterparty": "Example Grocer", "currency": "CAD", "total": "80.00", "count": 1},
            {"counterparty": "Example Streaming", "currency": "USD", "total": "9.99", "count": 1},
            {"counterparty": "Example Cafe", "currency": "CAD", "total": "9.75", "count": 2}
        ])
    );
    assert_eq!(
        body["totals"],
        json!([
            {"currency": "CAD", "total": "89.75", "count": 3},
            {"currency": "USD", "total": "9.99", "count": 1}
        ])
    );
    assert_eq!((&body["count"], &body["limit"]), (&json!(3), &json!(50)));

    let top = api
        .get(
            Some(&token),
            "/api/v1/reports/spending?from=2026-02-01&to=2026-03-31&limit=1",
        )
        .await?
        .json()?;
    assert_eq!(top["counterparties"][0]["counterparty"], "Example Hardware");
    assert_eq!(top["counterparties"].as_array().unwrap().len(), 1);
    assert_eq!(
        top["totals"][0]["total"], "209.75",
        "totals cover every counterparty, not just the page"
    );
    Ok(())
}

#[sqlx::test]
async fn spending_groups_records_without_a_counterparty_by_their_description(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let imported = |external_id: &str, amount: &str, counterparty: Value, description: Value| {
        json!({
            "kind": "transaction", "external_id": external_id, "occurred_on": "2026-02-10",
            "amount": amount, "currency": "CAD",
            "counterparty": counterparty, "description": description
        })
    };
    api.add_records(json!([
        imported("i1", "-10.00", Value::Null, json!("EXAMPLE PHARMACY #12")),
        imported("i2", "-5.00", Value::Null, json!("EXAMPLE PHARMACY #12")),
        imported("i3", "-30.00", json!("  "), json!("EXAMPLE TRANSIT")),
        imported("i4", "-1.00", Value::Null, Value::Null),
        imported(
            "i5",
            "-20.00",
            json!("Example Cafe"),
            json!("latte and a muffin")
        ),
    ]))
    .await?;

    let body = api
        .get(
            Some(&token),
            "/api/v1/reports/spending?from=2026-02-01&to=2026-02-28",
        )
        .await?
        .json()?;

    assert_eq!(
        body["counterparties"],
        json!([
            {"counterparty": "EXAMPLE TRANSIT", "currency": "CAD", "total": "30.00", "count": 1},
            {"counterparty": "Example Cafe", "currency": "CAD", "total": "20.00", "count": 1},
            {"counterparty": "EXAMPLE PHARMACY #12", "currency": "CAD", "total": "15.00", "count": 2},
            {"counterparty": null, "currency": "CAD", "total": "1.00", "count": 1}
        ])
    );
    Ok(())
}

#[sqlx::test]
async fn spending_defaults_to_the_current_month(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.reader().await?;
    let (first, today): (String, String) = sqlx::query_as(
        "SELECT to_char(date_trunc('month', current_date), 'YYYY-MM-DD'),
                to_char(current_date, 'YYYY-MM-DD')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    api.add_records(json!([
        spend("now", &today, "-3.00", "CAD", "Example Cafe"),
        spend("old", "2000-01-01", "-50.00", "CAD", "Example Cafe")
    ]))
    .await?;

    let body = api
        .get(Some(&token), "/api/v1/reports/spending")
        .await?
        .json()?;
    assert_eq!((&body["from"], &body["to"]), (&json!(first), &json!(today)));
    assert_eq!(
        body["totals"],
        json!([{"currency": "CAD", "total": "3.00", "count": 1}])
    );

    let since = api
        .get(Some(&token), "/api/v1/reports/spending?from=1999-12-01")
        .await?
        .json()?;
    assert_eq!(since["totals"][0]["total"], "53.00");
    Ok(())
}

#[sqlx::test]
async fn reports_reject_bad_parameters(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    for (path, mentions) in [
        ("/api/v1/reports/spending?from=2026-02-30", "from"),
        (
            "/api/v1/reports/spending?from=2026-03-01&to=2026-02-01",
            "from",
        ),
        ("/api/v1/reports/spending?limit=501", "500"),
        ("/api/v1/reports/spending?kind=bill", "kind"),
        ("/api/v1/reports/monthly?kind=spaceship", "transaction"),
        ("/api/v1/reports/monthly?to=2026-1-1x", "to"),
        (
            "/api/v1/reports/monthly?from=2026-03-01&to=2026-02-01",
            "from",
        ),
        ("/api/v1/reports/balances?as_of=today", "as_of"),
        ("/api/v1/reports/balances?account=x", "account"),
    ] {
        let message = rejected(&api, &token, path).await?;
        assert!(message.contains(mentions), "{path}: {message}");
    }
    Ok(())
}

#[sqlx::test]
async fn monthly_sums_one_kind_per_month_and_currency(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    some_spending(&api).await?;
    api.add_records(json!([record("bill", "bill-mar", "2026-03-31", "61.20")]))
        .await?;

    let reply = api
        .get(
            Some(&token),
            "/api/v1/reports/monthly?from=2026-02-01&to=2026-03-31",
        )
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(
        (&body["kind"], &body["from"], &body["to"]),
        (
            &json!("transaction"),
            &json!("2026-02-01"),
            &json!("2026-03-31")
        )
    );
    assert_eq!(
        body["months"],
        json!([
            {"month": "2026-02", "currency": "CAD", "total": "2410.25", "count": 4},
            {"month": "2026-02", "currency": "USD", "total": "-9.99", "count": 1},
            {"month": "2026-03", "currency": "CAD", "total": "-120.00", "count": 1}
        ])
    );

    let bills = api
        .get(
            Some(&token),
            "/api/v1/reports/monthly?kind=bill&from=2026-03-01&to=2026-03-31",
        )
        .await?
        .json()?;
    assert_eq!(
        bills["months"],
        json!([{"month": "2026-03", "currency": "CAD", "total": "61.20", "count": 1}])
    );
    Ok(())
}

#[sqlx::test]
async fn monthly_defaults_to_the_last_twelve_months(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.reader().await?;
    let (from, today): (String, String) = sqlx::query_as(
        "SELECT to_char(date_trunc('month', current_date) - interval '11 months', 'YYYY-MM-DD'),
                to_char(current_date, 'YYYY-MM-DD')",
    )
    .fetch_one(&db)
    .await
    .unwrap();

    let body = api
        .get(Some(&token), "/api/v1/reports/monthly")
        .await?
        .json()?;
    assert_eq!((&body["from"], &body["to"]), (&json!(from), &json!(today)));
    assert_eq!(body["months"], json!([]));
    Ok(())
}

fn balance(external_id: &str, date: &str, amount: Option<&str>, account: Option<&str>) -> Value {
    let mut balance = json!({
        "kind": "balance", "external_id": external_id, "occurred_on": date,
        "amount": amount, "currency": amount.map(|_| "CAD")
    });
    if let Some(name) = account {
        balance["account"] = json!({"institution": "Example Bank", "name": name});
    }
    balance
}

#[sqlx::test]
async fn balances_are_the_latest_balance_per_account_as_of_a_date(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    api.add_records(json!([
        balance("chq-jan", "2026-01-31", Some("1000"), Some("Chequing")),
        balance("chq-feb", "2026-02-28", Some("1520.75"), Some("Chequing")),
        balance("chq-mar", "2026-03-31", Some("900.10"), Some("Chequing")),
        balance("sav-feb", "2026-02-15", Some("-250.5"), Some("Savings")),
        balance("loose", "2026-02-01", Some("42"), None),
        spend("tx", "2026-03-01", "-5.00", "CAD", "Example Cafe"),
    ]))
    .await?;
    // A balance without an amount, stored before balances needed one:
    // reports skip it.
    sqlx::query(
        "INSERT INTO records (kind, source, external_id, occurred_on, account_id)
         SELECT 'balance', 'test-bot', 'chq-unknown', '2026-04-30', account_id
         FROM records WHERE external_id = 'chq-jan'",
    )
    .execute(&api.db)
    .await?;

    let reply = api
        .get(Some(&token), "/api/v1/reports/balances?as_of=2026-02-28")
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(body["as_of"], "2026-02-28");
    let rows: Vec<(Value, Value, Value)> = body["balances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["account"].clone(),
                b["occurred_on"].clone(),
                b["amount"].clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                json!("Example Bank / Chequing"),
                json!("2026-02-28"),
                json!("1520.75")
            ),
            (
                json!("Example Bank / Savings"),
                json!("2026-02-15"),
                json!("-250.50")
            ),
            (Value::Null, json!("2026-02-01"), json!("42.00")),
        ]
    );
    let chequing = &body["balances"][0];
    assert!(chequing["account_id"].is_i64());
    assert_eq!(chequing["currency"], "CAD");
    assert!(chequing["record_id"].is_i64());

    let earlier = api
        .get(Some(&token), "/api/v1/reports/balances?as_of=2026-02-27")
        .await?
        .json()?;
    assert_eq!(earlier["balances"][0]["amount"], "1000.00");

    let latest = api
        .get(Some(&token), "/api/v1/reports/balances")
        .await?
        .json()?;
    assert!(latest["as_of"].is_string(), "defaults to today: {latest}");
    assert_eq!(latest["balances"][0]["amount"], "900.10");
    assert_eq!(latest["balances"][0]["occurred_on"], "2026-03-31");
    Ok(())
}

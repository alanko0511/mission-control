//! The REST API under `/api/v1` through the axum router: bearer-token
//! auth, the shared JSON error shape and every read endpoint against a
//! real Postgres with an in-memory search index and a fake extractor.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use mission_control::ingest::Metadata;
use mission_control::tokens::Scope;
use serde_json::{Value, json};
use sqlx::PgPool;
use test_support::api::Api;
use test_support::{DESCRIPTION, multipart};

fn bill() -> anyhow::Result<Metadata> {
    Ok(serde_json::from_value(json!({
        "title": "March power bill",
        "correspondent": "Example Utility",
        "doc_type": "bill",
        "doc_date": "2026-03-31",
        "amounts": [{"label": "due", "amount": "61.20", "currency": "CAD"}],
        "tags": ["power"]
    }))?)
}

#[sqlx::test]
async fn get_document_returns_metadata_text_records_and_page_url(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()?).await?;
    api.add_records(json!([{
        "kind": "bill", "external_id": "power-2026-03", "occurred_on": "2026-03-31",
        "amount": "61.20", "currency": "CAD", "document_id": id
    }]))
    .await?;

    let reply = api
        .get(Some(&token), &format!("/api/v1/documents/{id}"))
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(body["id"], id);
    assert_eq!(body["title"], "March power bill");
    assert_eq!(body["description"], DESCRIPTION);
    assert_eq!(body["correspondent"], "Example Utility");
    assert_eq!(body["original_filename"], "march.pdf");
    assert_eq!(body["markdown"], "extracted 14 bytes");
    assert_eq!(
        body["url"],
        format!("https://records.example.com/documents/{id}")
    );
    let record = &body["records"][0];
    assert_eq!(record["external_id"], "power-2026-03");
    assert_eq!(record["amount"], "61.20", "exact decimal string: {record}");
    assert!(record.get("occurred_on_ts").is_none(), "{record}");
    assert!(
        body.get("file_ref").is_none(),
        "internal path is not exposed"
    );
    Ok(())
}

#[sqlx::test]
async fn read_endpoints_reject_missing_bad_and_unscoped_tokens(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()?).await?;
    let writer = api.token("writer-bot", &[Scope::Write]).await?;
    let path = format!("/api/v1/documents/{id}");

    for token in [None, Some("mc_not_a_real_token")] {
        let reply = api.get(token, &path).await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.error_code()?, "unauthorized");
        assert_eq!(reply.header(header::WWW_AUTHENTICATE)?, "Bearer");
    }

    let reply = api.get(Some(&writer), &path).await?;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.error_code()?, "forbidden");
    Ok(())
}

#[sqlx::test]
async fn whoami_shows_the_token_name_and_scopes_never_the_token(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    for (name, scopes, scope) in [
        ("reader-bot", vec![Scope::Read], "read"),
        ("writer-bot", vec![Scope::Write], "write"),
        ("example-bot", vec![Scope::Write, Scope::Read], "read/write"),
    ] {
        let token = api.token(name, &scopes).await?;

        let reply = api.get(Some(&token), "/api/v1/whoami").await?;

        assert_eq!(reply.status, StatusCode::OK, "{name}");
        assert_eq!(
            reply.json()?,
            json!({"name": name, "scope": scope, "scopes": scope.split('/').collect::<Vec<_>>()})
        );
        assert!(!String::from_utf8_lossy(&reply.bytes).contains(&token));
    }

    let reply = api.get(None, "/api/v1/whoami").await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    assert_eq!(reply.error_code()?, "unauthorized");
    // Well-formed but unknown; built here so the hygiene check (mc-token)
    // has no token-shaped literal to flag.
    let unknown = format!("mc_{}", "0".repeat(64));
    let reply = api.get(Some(&unknown), "/api/v1/whoami").await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[sqlx::test]
async fn unknown_documents_and_paths_are_not_found(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;

    let reply = api.get(Some(&token), "/api/v1/documents/999999").await?;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code()?, "not_found");

    let reply = api.get(Some(&token), "/api/v1/no-such-endpoint").await?;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code()?, "not_found");

    let reply = api
        .get(Some(&token), "/api/v1/documents/not-a-number")
        .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.error_code()?, "invalid_request");
    Ok(())
}

fn transaction(external_id: &str, amount: &str) -> Value {
    json!({
        "kind": "transaction", "external_id": external_id, "occurred_on": "2026-02-10",
        "amount": amount, "currency": "CAD", "counterparty": "Example Cafe"
    })
}

/// A bill gets its amount due, a statement its closing balance.
fn dated(doc_type: &str, date: &str) -> anyhow::Result<Metadata> {
    let label = if doc_type == "statement" {
        "balance"
    } else {
        "due"
    };
    Ok(serde_json::from_value(json!({
        "doc_type": doc_type, "doc_date": date, "correspondent": "Example",
        "amounts": [{"label": label, "amount": "50.00", "currency": "CAD"}]
    }))?)
}

#[sqlx::test]
async fn search_finds_documents_and_records_with_every_filter(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    for (name, doc_type, date) in [
        ("power-jan.pdf", "bill", "2026-01-31"),
        ("power-feb.pdf", "bill", "2026-02-28"),
        ("bank-feb.pdf", "statement", "2026-02-28"),
    ] {
        api.add(name, name.as_bytes(), dated(doc_type, date)?)
            .await?;
    }
    api.add_records(json!([
        transaction("tx-1", "-4.50"),
        transaction("tx-2", "-120.00")
    ]))
    .await?;

    let everything = api
        .get(Some(&token), "/api/v1/search?query=example")
        .await?;
    assert_eq!(everything.status, StatusCode::OK);
    let found = everything.json()?;
    assert_eq!(found["documents"].as_array().unwrap().len(), 3);
    assert_eq!(found["records"].as_array().unwrap().len(), 2);
    assert!(
        found["documents"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("https://records.example.com/documents/")
    );
    assert_eq!(found["documents"][0]["description"], DESCRIPTION);

    let bills = api
        .get(
            Some(&token),
            "/api/v1/search?type=bill&date_from=2026-02-01&target=documents",
        )
        .await?
        .json()?;
    let documents = bills["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["original_filename"], "power-feb.pdf");
    assert_eq!(bills["records"], json!([]));

    let big = api
        .get(
            Some(&token),
            "/api/v1/search?query=cafe&amount_max=-100&target=records",
        )
        .await?
        .json()?;
    let records = big["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["external_id"], "tx-2");

    let limited = api
        .get(Some(&token), "/api/v1/search?limit=1")
        .await?
        .json()?;
    assert_eq!(limited["documents"].as_array().unwrap().len(), 1);
    Ok(())
}

#[sqlx::test]
async fn search_returns_records_like_the_records_list_with_exact_decimal_amounts(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let mut precise = transaction("tx-1", "-12.3456");
    precise["data"] = json!({"memo": "split bill"});
    api.add_records(json!([precise, transaction("tx-2", "-80")]))
        .await?;

    let found = api
        .get(
            Some(&token),
            "/api/v1/search?query=cafe&target=records&amount_min=-50",
        )
        .await?
        .json()?;

    let hit = &found["records"][0];
    assert_eq!(found["records"].as_array().unwrap().len(), 1, "{found}");
    assert_eq!(hit["amount"], "-12.3456", "exact decimal string: {hit}");
    assert_eq!(hit["occurred_on"], "2026-02-10");
    assert_eq!(hit["data"], json!({"memo": "split bill"}));
    assert!(
        hit.get("occurred_on_ts").is_none(),
        "internal sort field is not exposed: {hit}"
    );
    let listed = api
        .get(Some(&token), "/api/v1/records?q=cafe&min_amount=-50")
        .await?
        .json()?;
    assert_eq!(hit, &listed["records"][0], "same shape as records list");

    let rounded = api
        .get(Some(&token), "/api/v1/search?query=cafe&amount_max=-50")
        .await?
        .json()?;
    assert_eq!(rounded["records"][0]["amount"], "-80.00");
    Ok(())
}

#[sqlx::test]
async fn search_limit_is_1_to_500_like_the_lists_and_defaults_to_20(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let many: Vec<Value> = (0..150)
        .map(|i| transaction(&format!("tx-{i}"), "-1.00"))
        .collect();
    api.add_records(Value::Array(many)).await?;
    let hits = |body: Value| body["records"].as_array().unwrap().len();

    let default = api.get(Some(&token), "/api/v1/search").await?.json()?;
    assert_eq!(hits(default), 20);
    let most = api
        .get(Some(&token), "/api/v1/search?limit=500")
        .await?
        .json()?;
    assert_eq!(hits(most), 150);

    for limit in ["0", "501"] {
        let reply = api
            .get(Some(&token), &format!("/api/v1/search?limit={limit}"))
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "limit={limit}");
        assert_eq!(reply.error_code()?, "invalid_request");
        let message = reply.json()?["error"]["message"].to_string();
        assert!(message.contains("between 1 and 500"), "{message}");
    }
    Ok(())
}

#[sqlx::test]
async fn search_rejects_bad_parameters(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    for query in [
        "date_from=yesterday",
        "target=everything",
        "amount_min=lots",
        "limit=-1",
        "sql=select+1",
    ] {
        let reply = api
            .get(Some(&token), &format!("/api/v1/search?{query}"))
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(reply.error_code()?, "invalid_request", "{query}");
    }
    let reply = api.get(None, "/api/v1/search").await?;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[sqlx::test]
async fn download_streams_the_original_with_name_type_length_and_hash(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let bytes = b"%PDF-1.4 relev\xc3\xa9 de mars";
    let id = api.add("Relevé mars.pdf", bytes, bill()?).await?;

    let reply = api
        .get(Some(&token), &format!("/api/v1/documents/{id}/file"))
        .await?;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.bytes, bytes);
    assert_eq!(reply.header(header::CONTENT_TYPE)?, "application/pdf");
    assert_eq!(
        reply.header(header::CONTENT_LENGTH)?,
        bytes.len().to_string()
    );
    assert_eq!(
        reply.header(header::CONTENT_DISPOSITION)?,
        "attachment; filename=\"Relev_ mars.pdf\"; filename*=UTF-8''Relev%C3%A9%20mars.pdf"
    );
    assert_eq!(reply.header("x-content-sha256")?, sha256_hex(bytes));
    assert_eq!(reply.header(header::X_CONTENT_TYPE_OPTIONS)?, "nosniff");
    Ok(())
}

#[sqlx::test]
async fn download_errors_tell_unknown_documents_from_lost_files(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.reader().await?;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()?).await?;
    let path = format!("/api/v1/documents/{id}/file");

    assert_eq!(api.get(None, &path).await?.status, StatusCode::UNAUTHORIZED);

    let reply = api
        .get(Some(&token), "/api/v1/documents/999999/file")
        .await?;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code()?, "not_found");

    let root = api.harness.originals.path().to_owned();
    for shard in std::fs::read_dir(&root).unwrap() {
        let shard = shard.unwrap().path();
        if shard.is_dir() && !shard.ends_with(".tmp") {
            std::fs::remove_dir_all(shard).unwrap();
        }
    }
    let reply = api.get(Some(&token), &path).await?;
    assert_eq!(reply.status, StatusCode::GONE);
    assert_eq!(reply.error_code()?, "original_missing");
    let message = reply.json()?["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!message.contains(root.to_str().unwrap()), "{message}");
    assert!(!message.contains('/'), "no paths: {message}");
    Ok(())
}

#[sqlx::test]
async fn upload_stores_the_file_with_its_description_and_metadata(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let body = multipart(
        &[
            ("description", "  March power bill for the house  "),
            ("title", "March power bill"),
            ("doc_type", "bill"),
            ("doc_date", "2026-03-31"),
            ("correspondent", "Example Utility"),
            ("tags", "power,house"),
            ("tags", "2026"),
            (
                "amounts",
                r#"[{"amount": "61.20", "currency": "CAD", "label": "due"}]"#,
            ),
        ],
        Some(("march.pdf", b"%PDF-1.4 march")),
    );

    let reply = api
        .post_form(Some(&token), "/api/v1/documents", body)
        .await?;

    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json()?);
    let body = reply.json()?;
    let id = body["id"].as_i64().expect("id");
    assert_eq!(body["duplicate"], false);
    assert!(body["job_id"].is_i64());
    assert_eq!(
        body["url"],
        format!("https://records.example.com/documents/{id}")
    );
    let document = &body["document"];
    assert_eq!(document["id"], id);
    assert_eq!(document["description"], "March power bill for the house");
    assert_eq!(document["title"], "March power bill");
    assert_eq!(document["doc_type"], "bill");
    assert_eq!(document["doc_date"], "2026-03-31");
    assert_eq!(document["correspondent"], "Example Utility");
    assert_eq!(document["tags"], json!(["power", "house", "2026"]));
    assert_eq!(
        document["amounts"],
        json!([{"amount": "61.20", "currency": "CAD", "label": "due"}])
    );
    assert_eq!(document["original_filename"], "march.pdf");
    assert_eq!(document["source"], "writer-bot");
    assert_eq!(document["extraction_status"], "succeeded");
    assert!(document.get("file_ref").is_none());

    let stored = api
        .get(
            Some(&api.reader().await?),
            &format!("/api/v1/documents/{id}"),
        )
        .await?;
    assert_eq!(stored.json()?["title"], "March power bill");
    Ok(())
}

#[sqlx::test]
async fn uploading_the_same_bytes_twice_returns_the_existing_document(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;
    let first = api
        .post_form(
            Some(&token),
            "/api/v1/documents",
            multipart(
                &[("description", DESCRIPTION), ("title", "First")],
                Some(("a.pdf", b"%PDF-1.4 same")),
            ),
        )
        .await?;
    assert_eq!(first.status, StatusCode::CREATED);
    let id = first.json()?["id"].as_i64().unwrap();

    let again = api
        .post_form(
            Some(&token),
            "/api/v1/documents",
            multipart(
                &[("description", "Another summary"), ("title", "Second")],
                Some(("b.pdf", b"%PDF-1.4 same")),
            ),
        )
        .await?;

    assert_eq!(again.status, StatusCode::OK, "{}", again.json()?);
    let body = again.json()?;
    assert_eq!(body["duplicate"], true);
    assert_eq!(body["id"], id);
    assert_eq!(body["document"]["title"], "First", "metadata kept");
    assert_eq!(
        body["document"]["description"], "Another summary",
        "a new description replaces the stored one"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 1);
    Ok(())
}

fn upload_body() -> Vec<u8> {
    multipart(
        &[("description", DESCRIPTION)],
        Some(("a.pdf", b"%PDF-1.4 a")),
    )
}

#[sqlx::test]
async fn upload_needs_a_valid_write_token(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    for token in [None, Some("mc_not_a_real_token")] {
        let reply = api
            .post_form(token, "/api/v1/documents", upload_body())
            .await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.error_code()?, "unauthorized");
    }
    let reader = api.reader().await?;
    let reply = api
        .post_form(Some(&reader), "/api/v1/documents", upload_body())
        .await?;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.error_code()?, "forbidden");
    Ok(())
}

#[sqlx::test]
async fn upload_rejects_bad_forms_with_their_codes(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;
    let file = Some(("a.pdf", b"%PDF-1.4 a".as_slice()));
    let too_long = "x".repeat(2001);
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "no description",
            multipart(&[], file),
            "description_required",
        ),
        (
            "blank description",
            multipart(&[("description", "   ")], file),
            "description_required",
        ),
        (
            "description too long",
            multipart(&[("description", &too_long)], file),
            "invalid_request",
        ),
        (
            "bad doc_date",
            multipart(
                &[("description", DESCRIPTION), ("doc_date", "31/03/2026")],
                file,
            ),
            "invalid_request",
        ),
        (
            "bad amounts",
            multipart(&[("description", DESCRIPTION), ("amounts", "12.34")], file),
            "invalid_request",
        ),
        (
            "bad amount value",
            multipart(
                &[
                    ("description", DESCRIPTION),
                    ("amounts", r#"[{"amount": "lots", "currency": "CAD"}]"#),
                ],
                file,
            ),
            "invalid_amount",
        ),
        (
            "unknown field",
            multipart(&[("description", DESCRIPTION), ("titel", "typo")], file),
            "invalid_request",
        ),
        (
            "no file",
            multipart(&[("description", DESCRIPTION)], None),
            "invalid_request",
        ),
        (
            "empty file",
            multipart(&[("description", DESCRIPTION)], Some(("a.pdf", b""))),
            "invalid_request",
        ),
    ];
    for (case, body, code) in cases {
        let reply = api
            .post_form(Some(&token), "/api/v1/documents", body)
            .await?;
        assert_eq!(
            reply.status,
            StatusCode::BAD_REQUEST,
            "{case}: {}",
            reply.json()?
        );
        assert_eq!(reply.error_code()?, code, "{case}");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    Ok(())
}

/// A new document breaking several rules gets one error naming all of
/// them: the first one's code, every message in order joined with "; "
/// (description, then each amount, then the required amounts).
#[sqlx::test]
async fn upload_reports_every_broken_rule_in_order(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;
    let too_long = "x".repeat(2001);
    let body = multipart(
        &[
            ("description", &too_long),
            ("doc_type", "statement"),
            (
                "amounts",
                r#"[{"label": "total", "amount": "12,50", "currency": "CAD"},
                    {"amount": "1.00001"}]"#,
            ),
        ],
        Some(("a.pdf", b"%PDF-1.4 several problems".as_slice())),
    );
    let reply = api
        .post_form(Some(&token), "/api/v1/documents", body)
        .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.json()?,
        json!({"error": {
            "code": "invalid_request",
            "message": "description is 2001 characters long; the maximum is 2000; \
                        amount \"12,50\" is not a decimal number like \"-12.50\"; \
                        currency is required when amount is set; \
                        amount \"1.00001\" has more than 4 decimal places; \
                        doc_type \"statement\" needs its closing balance: an amount labelled \
                        \"balance\", \"closing balance\" or \"closing\", e.g. amounts \
                        [{\"label\": \"balance\", \"amount\": \"1234.56\", \"currency\": \"CAD\"}]"
        }})
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await?;
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test]
async fn upload_of_a_file_over_the_limit_is_payload_too_large(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    // The test router allows 4096-byte files.
    let body = multipart(
        &[("description", DESCRIPTION)],
        Some(("big.pdf", &[b'x'; 4097])),
    );
    let reply = api
        .post_form(Some(&token), "/api/v1/documents", body)
        .await?;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(reply.error_code()?, "payload_too_large");
    Ok(())
}

#[sqlx::test]
async fn put_description_replaces_it_and_returns_the_document(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()?).await?;

    let reply = api
        .send_json(
            "PUT",
            Some(&token),
            &format!("/api/v1/documents/{id}/description"),
            &json!({"description": "  Corrected: April power bill  "}),
        )
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    assert_eq!(body["id"], id);
    assert_eq!(body["description"], "Corrected: April power bill");
    assert_eq!(body["title"], "March power bill");
    assert_eq!(
        body["url"],
        format!("https://records.example.com/documents/{id}")
    );
    let found = api
        .get(Some(&api.reader().await?), "/api/v1/search?query=corrected")
        .await?
        .json()?;
    assert_eq!(found["documents"][0]["id"], id, "re-indexed: {found}");
    Ok(())
}

#[sqlx::test]
async fn put_description_errors(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let writer = api.writer().await?;
    let reader = api.reader().await?;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()?).await?;
    let path = format!("/api/v1/documents/{id}/description");
    let valid = json!({"description": "New summary"});

    for token in [None, Some("mc_not_a_real_token")] {
        let reply = api.send_json("PUT", token, &path, &valid).await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.error_code()?, "unauthorized");
    }
    let reply = api.send_json("PUT", Some(&reader), &path, &valid).await?;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.error_code()?, "forbidden");

    let reply = api
        .send_json(
            "PUT",
            Some(&writer),
            "/api/v1/documents/999999/description",
            &valid,
        )
        .await?;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code()?, "not_found");

    for body in [
        json!({}),
        json!({"description": "   "}),
        json!({"description": "x".repeat(2001)}),
        json!({"description": 7}),
        json!({"description": "ok", "title": "not editable here"}),
    ] {
        let reply = api.send_json("PUT", Some(&writer), &path, &body).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(reply.error_code()?, "invalid_request", "{body}");
    }

    let not_json = Request::put(&path)
        .header(header::AUTHORIZATION, format!("Bearer {writer}"))
        .body(Body::from("description=x"))
        .unwrap();
    let reply = api.send(not_json).await?;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(reply.error_code()?, "invalid_request");

    let stored = api
        .get(Some(&reader), &format!("/api/v1/documents/{id}"))
        .await?
        .json()?;
    assert_eq!(stored["description"], DESCRIPTION, "unchanged");
    Ok(())
}

#[sqlx::test]
async fn a_wrong_method_is_method_not_allowed_in_the_error_shape(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let writer = api.writer().await?;
    let reply = api
        .send_json(
            "PATCH",
            Some(&writer),
            "/api/v1/documents/1/description",
            &json!({"description": "x"}),
        )
        .await?;
    assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(reply.error_code()?, "method_not_allowed");
    Ok(())
}

fn batch() -> Value {
    json!({"records": [
        {
            "kind": "transaction", "external_id": "tx-1", "occurred_on": "2026-02-10",
            "amount": "-4.50", "currency": "cad", "counterparty": "Example Cafe",
            "account": {"institution": "Example Bank", "name": "Chequing"}
        },
        {
            "kind": "balance", "source": "example-bank", "external_id": "bal-2026-02",
            "occurred_on": "2026-02-28", "amount": 1520.75, "currency": "CAD"
        }
    ]})
}

#[sqlx::test]
async fn add_records_upserts_a_batch_idempotently(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;

    let reply = api
        .send_json("POST", Some(&token), "/api/v1/records", &batch())
        .await?;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json()?);
    let body = reply.json()?;
    let records = body["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["source"], "writer-bot", "defaults to the bot");
    assert_eq!(records[0]["external_id"], "tx-1");
    assert_eq!(records[0]["status"], "inserted");
    assert_eq!(records[1]["source"], "example-bank");
    assert_eq!(records[1]["status"], "inserted");
    let ids = [records[0]["id"].clone(), records[1]["id"].clone()];

    let again = api
        .send_json("POST", Some(&token), "/api/v1/records", &batch())
        .await?
        .json()?;
    assert_eq!(again["records"][0]["status"], "unchanged");
    assert_eq!(again["records"][1]["status"], "unchanged");
    assert_eq!(
        [
            again["records"][0]["id"].clone(),
            again["records"][1]["id"].clone()
        ],
        ids
    );

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);

    let found = api
        .get(
            Some(&api.reader().await?),
            "/api/v1/search?query=cafe&target=records",
        )
        .await?
        .json()?;
    assert_eq!(
        found["records"][0]["external_id"], "tx-1",
        "indexed: {found}"
    );
    Ok(())
}

#[sqlx::test]
async fn add_records_writes_nothing_if_any_record_is_invalid(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;
    let mut bad = batch();
    bad["records"].as_array_mut().unwrap().push(json!({
        "kind": "transaction", "external_id": "tx-bad", "occurred_on": "2026-02-11",
        "amount": "12.00"
    }));

    let reply = api
        .send_json("POST", Some(&token), "/api/v1/records", &bad)
        .await?;

    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.error_code()?, "invalid_currency");
    assert_eq!(
        reply.json()?["error"]["message"],
        "records[2]: currency is required when amount is set"
    );

    let mut no_amount = batch();
    no_amount["records"].as_array_mut().unwrap().insert(
        1,
        json!({"kind": "balance", "external_id": "bal-x", "occurred_on": "2026-02-11"}),
    );
    let reply = api
        .send_json("POST", Some(&token), "/api/v1/records", &no_amount)
        .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.error_code()?, "amounts_required");
    assert_eq!(
        reply.json()?["error"]["message"],
        r#"records[1]: amount is required for kind "balance""#
    );

    let mut too_precise = batch();
    too_precise["records"][0]["amount"] = json!("-4.50001");
    let reply = api
        .send_json("POST", Some(&token), "/api/v1/records", &too_precise)
        .await?;
    assert_eq!(reply.error_code()?, "invalid_amount");

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test]
async fn add_records_rejects_bad_bodies_and_tokens(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let writer = api.writer().await?;
    let reader = api.reader().await?;

    for token in [None, Some("mc_not_a_real_token")] {
        let reply = api
            .send_json("POST", token, "/api/v1/records", &batch())
            .await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.error_code()?, "unauthorized");
    }
    let reply = api
        .send_json("POST", Some(&reader), "/api/v1/records", &batch())
        .await?;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.error_code()?, "forbidden");

    let too_many: Vec<Value> = (0..1001)
        .map(|i| transaction(&format!("tx-{i}"), "-1.00"))
        .collect();
    for body in [
        json!([]),
        json!({"records": [{"kind": "transaction"}]}),
        json!({"records": [{"kind": "spaceship", "external_id": "x", "occurred_on": "2026-01-01"}]}),
        json!({"records": [], "sql": "select 1"}),
        json!({"records": too_many}),
    ] {
        let reply = api
            .send_json("POST", Some(&writer), "/api/v1/records", &body)
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.json()?);
        assert_eq!(reply.error_code()?, "invalid_request");
    }
    Ok(())
}

#[sqlx::test]
async fn add_records_rejects_a_link_to_an_unknown_document(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let body = json!({"records": [{
        "kind": "bill", "external_id": "b-1", "occurred_on": "2026-03-31",
        "amount": "61.20", "currency": "CAD", "document_id": 999999
    }]});
    let reply = api
        .send_json("POST", Some(&token), "/api/v1/records", &body)
        .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.error_code()?, "invalid_request");
    Ok(())
}

#[sqlx::test]
async fn bots_reach_the_server_only_through_the_rest_api(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    let reply = api.send_json("POST", Some(&token), "/mcp", &ping).await?;

    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    Ok(())
}

/// The messages of rejections that existed before the typed error codes;
/// their wording is pinned so the codes can change without the messages
/// drifting.
#[sqlx::test]
async fn existing_rejection_messages_are_unchanged(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let file = Some(("a.pdf", b"%PDF-1.4 a".as_slice()));
    let amounts = |json: &'static str| [("description", DESCRIPTION), ("amounts", json)];
    let uploads: Vec<(Vec<u8>, &str)> = vec![
        (
            multipart(&[("description", DESCRIPTION)], Some(("a.pdf", b""))),
            "the file is empty",
        ),
        (
            multipart(
                &amounts(r#"[{"amount": "12,50", "currency": "CAD"}]"#),
                file,
            ),
            r#"amount "12,50" is not a decimal number like "-12.50""#,
        ),
        (
            multipart(
                &amounts(r#"[{"amount": "1", "currency": " dollars"}]"#),
                file,
            ),
            r#"currency " dollars" is not an ISO 4217 code like "CAD""#,
        ),
        (
            multipart(&amounts(r#"[{"amount": "1", "currency": ""}]"#), file),
            r#"currency "" is not an ISO 4217 code like "CAD""#,
        ),
        (
            multipart(
                &[("description", DESCRIPTION), ("doc_date", "31/03/2026")],
                file,
            ),
            r#"doc_date "31/03/2026" is not YYYY-MM-DD"#,
        ),
        (
            multipart(&[("description", DESCRIPTION), ("titel", "typo")], file),
            r#"unknown field "titel""#,
        ),
        (
            multipart(&[("description", DESCRIPTION)], None),
            r#"missing the "file" field"#,
        ),
        (
            multipart(&[("description", &"x".repeat(2001))], file),
            "description is 2001 characters long; the maximum is 2000",
        ),
    ];
    for (body, message) in uploads {
        let reply = api
            .post_form(Some(&token), "/api/v1/documents", body)
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{message}");
        assert_eq!(reply.json()?["error"]["message"], message);
    }

    let records = [
        (
            json!({"amount": "12,50"}),
            r#"records[0]: amount "12,50" is not a decimal number like "-12.50""#,
        ),
        (
            json!({"currency": "dollars"}),
            r#"records[0]: currency "DOLLARS" is not an ISO 4217 code like "CAD""#,
        ),
        (
            json!({"currency": null}),
            "records[0]: currency is required when amount is set",
        ),
        (
            json!({"kind": "gift"}),
            r#"records[0]: kind "gift" is not one of transaction, balance, bill, usage, order, tax_room"#,
        ),
    ];
    for (patch, message) in records {
        let mut record = transaction("tx-1", "-1.00");
        for (key, value) in patch.as_object().unwrap() {
            record[key] = value.clone();
        }
        let reply = api
            .send_json(
                "POST",
                Some(&token),
                "/api/v1/records",
                &json!({ "records": [record] }),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{message}");
        assert_eq!(reply.json()?["error"]["message"], message);
    }
    Ok(())
}

/// The required-field rules for a new document, with their codes and
/// messages; nothing is stored.
#[sqlx::test]
async fn upload_enforces_the_required_field_rules(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.writer().await?;
    let file = Some(("a.pdf", b"%PDF-1.4 a".as_slice()));
    /// Form fields besides the description, the code and the message.
    type Case = (
        Vec<(&'static str, &'static str)>,
        &'static str,
        &'static str,
    );
    let cases: Vec<Case> = vec![
        (
            vec![("doc_type", " Bill ")],
            "amounts_required",
            r#"doc_type "bill" needs at least one amount, e.g. amounts [{"label": "total", "amount": "42.50", "currency": "CAD"}]"#,
        ),
        (
            vec![
                ("doc_type", "statement"),
                (
                    "amounts",
                    r#"[{"label": "opening", "amount": "5", "currency": "CAD"}]"#,
                ),
            ],
            "amounts_required",
            r#"doc_type "statement" needs its closing balance: an amount labelled "balance", "closing balance" or "closing", e.g. amounts [{"label": "balance", "amount": "1234.56", "currency": "CAD"}]"#,
        ),
        (
            vec![("amounts", r#"[{"amount": "12.34567", "currency": "CAD"}]"#)],
            "invalid_amount",
            r#"amount "12.34567" has more than 4 decimal places"#,
        ),
        (
            vec![(
                "amounts",
                r#"[{"amount": "1234567890123456", "currency": "CAD"}]"#,
            )],
            "invalid_amount",
            r#"amount "1234567890123456" has more than 15 digits before the decimal point"#,
        ),
        (
            vec![("amounts", r#"[{"amount": "1.00", "currency": "dollars"}]"#)],
            "invalid_currency",
            r#"currency "dollars" is not an ISO 4217 code like "CAD""#,
        ),
        (
            vec![("amounts", r#"[{"amount": "1.00"}]"#)],
            "invalid_currency",
            "currency is required when amount is set",
        ),
    ];
    for (mut fields, code, message) in cases {
        fields.push(("description", DESCRIPTION));
        let reply = api
            .post_form(Some(&token), "/api/v1/documents", multipart(&fields, file))
            .await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{message}");
        assert_eq!(reply.error_code()?, code, "{message}");
        assert_eq!(reply.json()?["error"]["message"], message);
    }
    let accepted = api
        .post_form(
            Some(&token),
            "/api/v1/documents",
            multipart(
                &[
                    ("description", DESCRIPTION),
                    ("doc_type", "Statement"),
                    (
                        "amounts",
                        r#"[{"label": "Closing Balance", "amount": "-999999999999999.9999", "currency": "cad"}]"#,
                    ),
                ],
                file,
            ),
        )
        .await?;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.json()?);
    assert_eq!(
        accepted.json()?["document"]["amounts"][0]["amount"],
        "-999999999999999.9999",
        "stored exactly"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 1);
    Ok(())
}

/// Re-uploading stored bytes returns the existing document as before:
/// the new rules (description, amounts) do not apply to it.
#[sqlx::test]
async fn a_duplicate_without_a_description_returns_the_existing_document(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.writer().await?;
    let bytes = b"%PDF-1.4 stored bill".as_slice();
    let first = api
        .post_form(
            Some(&token),
            "/api/v1/documents",
            multipart(
                &[
                    ("description", DESCRIPTION),
                    ("doc_type", "bill"),
                    (
                        "amounts",
                        r#"[{"label": "due", "amount": "61.20", "currency": "CAD"}]"#,
                    ),
                ],
                Some(("bill.pdf", bytes)),
            ),
        )
        .await?;
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.json()?);

    for fields in [vec![], vec![("description", " "), ("doc_type", "bill")]] {
        let again = api
            .post_form(
                Some(&token),
                "/api/v1/documents",
                multipart(&fields, Some(("again.pdf", bytes))),
            )
            .await?;
        assert_eq!(again.status, StatusCode::OK, "{}", again.json()?);
        let body = again.json()?;
        assert_eq!(body["duplicate"], true);
        assert_eq!(body["id"], first.json()?["id"]);
        assert_eq!(body["document"]["description"], DESCRIPTION);
    }
    Ok(())
}

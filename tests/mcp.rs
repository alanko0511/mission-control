//! The MCP endpoint (`/mcp`, streamable HTTP, JSON-RPC) through the axum
//! router: bearer-token auth, scopes, and every tool against a real
//! Postgres with an in-memory search index and a fake extractor.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{DESCRIPTION, Harness};
use http_body_util::BodyExt;
use mission_control::http::router;
use mission_control::search::MemoryIndex;
use mission_control::tokens::{self, Scope};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

const PROTOCOL: &str = "2025-06-18";

struct Mcp {
    db: PgPool,
    harness: Harness,
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl Mcp {
    fn new(db: PgPool) -> Self {
        let harness = Harness::basic(&db);
        Self { db, harness }
    }

    fn with_real_extraction(db: PgPool) -> Self {
        let harness = Harness::new(&db, common::local_extractor(), MemoryIndex::default());
        Self { db, harness }
    }

    async fn token(&self, name: &str, scopes: &[Scope]) -> String {
        tokens::create(&self.db, name, scopes).await.unwrap()
    }

    /// POST one JSON-RPC message to `/mcp` with `Host: localhost`.
    async fn post(&self, token: Option<&str>, message: Value) -> Reply {
        self.post_to_host("localhost", token, message).await
    }

    async fn post_to_host(&self, host: &str, token: Option<&str>, message: Value) -> Reply {
        let mut request = Request::post("/mcp")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let request = request.body(Body::from(message.to_string())).unwrap();
        let response = router(self.harness.state(&self.db, 4096))
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn initialize(&self, token: &str) -> Reply {
        self.post(
            Some(token),
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL,
                    "capabilities": {},
                    "clientInfo": {"name": "test-client", "version": "1.0"}
                }
            }),
        )
        .await
    }

    /// `tools/call`; returns the JSON-RPC `result`.
    async fn call(&self, token: &str, tool: &str, arguments: Value) -> Value {
        let reply = self
            .post(
                Some(token),
                json!({
                    "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                    "params": {"name": tool, "arguments": arguments}
                }),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.body["result"].clone()
    }
}

#[sqlx::test]
async fn initialize_and_list_tools_with_a_token(db: PgPool) {
    let mcp = Mcp::new(db);
    let token = mcp.token("reader", &[Scope::Read]).await;

    let init = mcp.initialize(&token).await;
    assert_eq!(init.status, StatusCode::OK, "{}", init.body);
    assert_eq!(init.body["result"]["serverInfo"]["name"], "mission-control");
    assert!(init.body["result"]["capabilities"]["tools"].is_object());

    let list = mcp
        .post(
            Some(&token),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let mut names: Vec<&str> = list.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    // Deleting and re-extracting documents are host-only CLI commands.
    assert!(
        !names
            .iter()
            .any(|name| name.contains("delete") || name.contains("extract")),
        "{names:?}"
    );
    assert_eq!(
        names,
        [
            "add_records",
            "get_document",
            "query",
            "search",
            "set_description",
            "upload_document"
        ]
    );
}

#[sqlx::test]
async fn a_missing_or_bad_token_is_rejected(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});

    let missing = mcp.post(None, ping.clone()).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(missing.headers[header::WWW_AUTHENTICATE], "Bearer");

    let unknown = mcp.post(Some(&tokens::generate()), ping.clone()).await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);

    let token = mcp.token("old-bot", &[Scope::Read]).await;
    tokens::revoke(&db, "old-bot").await.unwrap();
    let revoked = mcp.post(Some(&token), ping).await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn only_allowed_hosts_are_served(db: PgPool) {
    let mcp = Mcp::new(db);
    let token = mcp.token("reader", &[Scope::Read]).await;
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
    let reply = mcp
        .post_to_host("attacker.example.com", Some(&token), ping)
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap_or_default()
}

fn transaction(external_id: &str, amount: &str) -> Value {
    json!({
        "kind": "transaction", "external_id": external_id, "occurred_on": "2026-03-02",
        "amount": amount, "currency": "CAD", "counterparty": "Example Cafe"
    })
}

#[sqlx::test]
async fn add_records_needs_write_and_is_idempotent(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let reader = mcp.token("reader", &[Scope::Read]).await;
    let writer = mcp.token("bank-bot", &[Scope::Read, Scope::Write]).await;
    let batch = json!({"records": [transaction("tx-1", "-4.50"), transaction("tx-2", "-3")]});

    let denied = mcp.call(&reader, "add_records", batch.clone()).await;
    assert_eq!(denied["isError"], true);
    assert_eq!(text(&denied), "this token lacks the write scope");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);

    let added = mcp.call(&writer, "add_records", batch.clone()).await;
    assert_eq!(added["isError"], false, "{added}");
    let saved = &added["structuredContent"]["records"];
    assert_eq!(saved[0]["status"], "inserted");
    assert_eq!(saved[0]["source"], "bank-bot", "source defaults to the bot");
    assert_eq!(saved[1]["external_id"], "tx-2");
    assert_eq!(mcp.harness.index.records().len(), 2);

    let again = mcp.call(&writer, "add_records", batch).await;
    assert_eq!(
        again["structuredContent"]["records"][0]["status"],
        "unchanged"
    );

    let invalid = mcp
        .call(
            &writer,
            "add_records",
            json!({"records": [transaction("tx-3", "1,5")]}),
        )
        .await;
    assert_eq!(invalid["isError"], true);
    assert!(
        text(&invalid).starts_with("records[0]: amount"),
        "{invalid}"
    );
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[sqlx::test]
async fn upload_document_runs_the_ingest_pipeline(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let reader = mcp.token("reader", &[Scope::Read]).await;
    let writer = mcp.token("home-bot", &[Scope::Write]).await;
    let upload = json!({
        "filename": "bill-2026-02.pdf",
        "description": DESCRIPTION, "content_base64": base64(b"%PDF-1.4 february bill"),
        "metadata": {
            "correspondent": "Example Power", "doc_type": "bill", "doc_date": "2026-02-28",
            "owner": "Owner A", "tags": ["utilities"],
            "amounts": [{"label": "total", "amount": "81.20", "currency": "CAD"}]
        }
    });

    let denied = mcp.call(&reader, "upload_document", upload.clone()).await;
    assert_eq!(denied["isError"], true);
    assert_eq!(text(&denied), "this token lacks the write scope");

    let created = mcp.call(&writer, "upload_document", upload.clone()).await;
    assert_eq!(created["isError"], false, "{created}");
    let document = &created["structuredContent"];
    let id = document["document_id"].as_i64().unwrap();
    assert_eq!(document["duplicate"], false);
    assert_eq!(document["extraction_status"], "succeeded");
    assert_eq!(
        document["url"],
        format!("https://records.example.com/documents/{id}")
    );
    let (correspondent, source, uploaded_by): (String, String, String) = sqlx::query_as(
        "SELECT correspondent, source, extra->>'uploaded_by' FROM documents WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        (
            correspondent.as_str(),
            source.as_str(),
            uploaded_by.as_str()
        ),
        ("Example Power", "home-bot", "home-bot")
    );

    let again = mcp.call(&writer, "upload_document", upload).await;
    assert_eq!(again["structuredContent"]["duplicate"], true);
    assert_eq!(again["structuredContent"]["document_id"], id);
}

#[sqlx::test]
async fn upload_document_rejects_bad_input(db: PgPool) {
    let mcp = Mcp::new(db);
    let writer = mcp.token("home-bot", &[Scope::Write]).await;
    let cases = [
        (
            json!({"filename": "a.pdf", "description": DESCRIPTION, "content_base64": "not base64!"}),
            "base64",
        ),
        (
            json!({"filename": "a.pdf", "description": DESCRIPTION, "content_base64": base64(&[b'x'; 5000])}),
            "larger than 4096 bytes",
        ),
        (
            json!({"filename": "a.pdf", "description": DESCRIPTION, "content_base64": ""}),
            "empty",
        ),
        (
            json!({"filename": "a.pdf", "description": DESCRIPTION, "content_base64": base64(b"%PDF"),
                   "metadata": {"amounts": [{"amount": "1,0", "currency": "CAD"}]}}),
            "amount",
        ),
    ];
    for (arguments, expected) in cases {
        let result = mcp.call(&writer, "upload_document", arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        assert!(text(&result).contains(expected), "{expected}: {result}");
    }
}

#[sqlx::test]
async fn request_bodies_over_the_mcp_limit_are_refused(db: PgPool) {
    let mcp = Mcp::new(db);
    let writer = mcp.token("home-bot", &[Scope::Write]).await;
    let huge = "A".repeat(80 * 1024); // the test limit is 64 KiB
    let reply = mcp
        .post(
            Some(&writer),
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": {"name": "upload_document",
                           "arguments": {"filename": "a.pdf", "description": DESCRIPTION, "content_base64": huge}}
            }),
        )
        .await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test]
async fn get_document_returns_text_metadata_records_and_a_link(db: PgPool) {
    let mcp = Mcp::new(db);
    let writer = mcp.token("home-bot", &[Scope::Read, Scope::Write]).await;
    let created = mcp
        .call(
            &writer,
            "upload_document",
            json!({"filename": "bill.pdf", "description": DESCRIPTION, "content_base64": base64(b"%PDF-1.4 a bill"),
                   "metadata": {"title": "February bill", "tags": ["utilities", "2026"]}}),
        )
        .await;
    let id = created["structuredContent"]["document_id"]
        .as_i64()
        .unwrap();
    let mut linked = transaction("tx-9", "-81.20");
    linked["document_id"] = json!(id);
    mcp.call(&writer, "add_records", json!({"records": [linked]}))
        .await;

    let result = mcp.call(&writer, "get_document", json!({"id": id})).await;
    assert_eq!(result["isError"], false, "{result}");
    let document = &result["structuredContent"];
    assert_eq!(document["id"], id);
    assert_eq!(document["title"], "February bill");
    assert_eq!(document["tags"], json!(["utilities", "2026"]));
    assert_eq!(document["markdown"], "extracted 15 bytes");
    assert_eq!(document["mime"], "application/pdf");
    assert_eq!(
        document["url"],
        format!("https://records.example.com/documents/{id}")
    );
    assert_eq!(document["records"][0]["external_id"], "tx-9");
    assert!(document.get("file_ref").is_none());

    let missing = mcp
        .call(&writer, "get_document", json!({"id": 999_999}))
        .await;
    assert_eq!(missing["isError"], true);
    assert_eq!(text(&missing), "document 999999 not found");

    let write_only = mcp.token("uploader", &[Scope::Write]).await;
    let denied = mcp
        .call(&write_only, "get_document", json!({"id": id}))
        .await;
    assert_eq!(text(&denied), "this token lacks the read scope");
}

#[sqlx::test]
async fn search_finds_documents_and_records_with_filters(db: PgPool) {
    let mcp = Mcp::new(db);
    let bot = mcp.token("home-bot", &[Scope::Read, Scope::Write]).await;
    for (name, doc_type, date) in [
        ("power-jan.pdf", "bill", "2026-01-31"),
        ("power-feb.pdf", "bill", "2026-02-28"),
        ("bank-feb.pdf", "statement", "2026-02-28"),
    ] {
        mcp.call(
            &bot,
            "upload_document",
            json!({"filename": name, "description": DESCRIPTION, "content_base64": base64(name.as_bytes()),
                   "metadata": {"doc_type": doc_type, "doc_date": date, "correspondent": "Example"}}),
        )
        .await;
    }
    mcp.call(
        &bot,
        "add_records",
        json!({"records": [transaction("tx-1", "-4.50"), transaction("tx-2", "-120.00")]}),
    )
    .await;

    let everything = mcp.call(&bot, "search", json!({"query": "example"})).await;
    assert_eq!(everything["isError"], false, "{everything}");
    let found = &everything["structuredContent"];
    assert_eq!(found["documents"].as_array().unwrap().len(), 3);
    assert_eq!(found["records"].as_array().unwrap().len(), 2);
    assert!(
        found["documents"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("https://records.example.com/documents/")
    );

    let bills = mcp
        .call(
            &bot,
            "search",
            json!({"query": "", "type": "bill", "date_from": "2026-02-01", "target": "documents"}),
        )
        .await;
    let documents = bills["structuredContent"]["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["original_filename"], "power-feb.pdf");
    assert_eq!(bills["structuredContent"]["records"], json!([]));

    let big = mcp
        .call(
            &bot,
            "search",
            json!({"query": "cafe", "amount_max": -100, "target": "records"}),
        )
        .await;
    let records = big["structuredContent"]["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["external_id"], "tx-2");

    let limited = mcp
        .call(&bot, "search", json!({"query": "", "limit": 1}))
        .await;
    assert_eq!(
        limited["structuredContent"]["documents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test]
async fn query_runs_read_only_sql_and_presets(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let bot = mcp.token("bank-bot", &[Scope::Read, Scope::Write]).await;
    mcp.call(
        &bot,
        "add_records",
        json!({"records": [transaction("tx-1", "-4.50"), transaction("tx-2", "-5.25")]}),
    )
    .await;

    let sql = mcp
        .call(
            &bot,
            "query",
            json!({"sql": "SELECT external_id, amount::text AS amount FROM records ORDER BY 1"}),
        )
        .await;
    assert_eq!(sql["isError"], false, "{sql}");
    assert_eq!(
        sql["structuredContent"]["rows"],
        json!([{"external_id": "tx-1", "amount": "-4.5000"},
               {"external_id": "tx-2", "amount": "-5.2500"}])
    );
    assert_eq!(sql["structuredContent"]["truncated"], false);

    let preset = mcp
        .call(
            &bot,
            "query",
            json!({"preset": {"name": "spending_by_counterparty",
                              "from": "2026-03-01", "to": "2026-03-31"}}),
        )
        .await;
    assert_eq!(
        preset["structuredContent"]["rows"],
        json!([{"counterparty": "Example Cafe", "currency": "CAD", "spent": "9.75", "transactions": 2}])
    );

    for write in [
        "DELETE FROM records",
        "INSERT INTO records (kind) VALUES ('bill')",
        "DROP TABLE records",
        "SELECT 1; DELETE FROM records",
        "UPDATE api_tokens SET revoked_at = now()",
    ] {
        let result = mcp.call(&bot, "query", json!({"sql": write})).await;
        assert_eq!(result["isError"], true, "{write}: {result}");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 2);

    for bad in [
        json!({}),
        json!({"sql": "SELECT 1", "preset": {"name": "latest_balances"}}),
    ] {
        let result = mcp.call(&bot, "query", bad).await;
        assert_eq!(text(&result), "give exactly one of sql or preset");
    }
}

#[sqlx::test]
async fn upload_document_requires_a_valid_description(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let writer = mcp.token("home-bot", &[Scope::Write]).await;
    let file = |extra: Value| {
        let mut arguments = json!({"filename": "a.pdf", "content_base64": base64(b"%PDF-1.4 a")});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        arguments
    };
    let cases = [
        (
            file(json!({})),
            "description is required: a short plain-text summary of the file",
        ),
        (
            file(json!({"description": " \n "})),
            "description must not be blank",
        ),
        (
            file(json!({"description": "x".repeat(2001)})),
            "description is 2001 characters long; the maximum is 2000",
        ),
    ];
    for (arguments, expected) in cases {
        let result = mcp.call(&writer, "upload_document", arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(text(&result), expected);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn the_upload_document_schema_marks_description_required(db: PgPool) {
    let mcp = Mcp::new(db);
    let token = mcp.token("reader", &[Scope::Read]).await;
    let list = mcp
        .post(
            Some(&token),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
    let tools = list.body["result"]["tools"].as_array().unwrap();
    let upload = tools
        .iter()
        .find(|tool| tool["name"] == "upload_document")
        .unwrap();
    let required = upload["inputSchema"]["required"].as_array().unwrap();
    assert!(required.contains(&json!("description")), "{upload}");
    assert_eq!(
        upload["inputSchema"]["properties"]["description"]["type"],
        "string"
    );
}

#[sqlx::test]
async fn get_document_returns_the_trimmed_description(db: PgPool) {
    let mcp = Mcp::new(db);
    let bot = mcp.token("home-bot", &[Scope::Read, Scope::Write]).await;
    let created = mcp
        .call(
            &bot,
            "upload_document",
            json!({"filename": "bill.pdf", "content_base64": base64(b"%PDF-1.4 a bill"),
                   "description": "  Water bill for May, paid by card. "}),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    let id = created["structuredContent"]["document_id"]
        .as_i64()
        .unwrap();

    let document = mcp.call(&bot, "get_document", json!({"id": id})).await;
    assert_eq!(
        document["structuredContent"]["description"],
        "Water bill for May, paid by card."
    );
}

#[sqlx::test]
async fn search_matches_description_words_and_returns_the_description(db: PgPool) {
    let mcp = Mcp::new(db);
    let bot = mcp.token("home-bot", &[Scope::Read, Scope::Write]).await;
    for (name, description) in [
        (
            "scan-0001.pdf",
            "Quarterly property tax notice from the municipality.",
        ),
        ("scan-0002.pdf", "Warranty card for the dishwasher."),
    ] {
        let created = mcp
            .call(
                &bot,
                "upload_document",
                json!({"filename": name, "content_base64": base64(name.as_bytes()),
                       "description": description}),
            )
            .await;
        assert_eq!(created["isError"], false, "{created}");
    }

    // "municipality" appears only in the first description: not in a file
    // name, the metadata or the extracted text.
    let found = mcp
        .call(
            &bot,
            "search",
            json!({"query": "municipality", "target": "documents"}),
        )
        .await;
    assert_eq!(found["isError"], false, "{found}");
    let documents = found["structuredContent"]["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 1, "{found}");
    assert_eq!(documents[0]["original_filename"], "scan-0001.pdf");
    assert_eq!(
        documents[0]["description"],
        "Quarterly property tax notice from the municipality."
    );
}

#[sqlx::test]
async fn set_description_updates_the_document_and_the_index(db: PgPool) {
    let mcp = Mcp::new(db);
    let bot = mcp.token("home-bot", &[Scope::Read, Scope::Write]).await;
    let created = mcp
        .call(
            &bot,
            "upload_document",
            json!({"filename": "scan.pdf", "content_base64": base64(b"%PDF-1.4 scan"),
                   "description": "Some letter."}),
        )
        .await;
    let id = created["structuredContent"]["document_id"]
        .as_i64()
        .unwrap();

    let set = mcp
        .call(
            &bot,
            "set_description",
            json!({"document_id": id, "description": "  Letter from the school about the field trip. "}),
        )
        .await;
    assert_eq!(set["isError"], false, "{set}");
    assert_eq!(
        set["structuredContent"],
        json!({
            "document_id": id,
            "description": "Letter from the school about the field trip.",
            "url": format!("https://records.example.com/documents/{id}")
        })
    );

    let document = mcp.call(&bot, "get_document", json!({"id": id})).await;
    assert_eq!(
        document["structuredContent"]["description"],
        "Letter from the school about the field trip."
    );
    let found = mcp
        .call(
            &bot,
            "search",
            json!({"query": "field trip", "target": "documents"}),
        )
        .await;
    assert_eq!(
        found["structuredContent"]["documents"][0]["id"], id,
        "{found}"
    );
}

#[sqlx::test]
async fn set_description_rejects_bad_calls(db: PgPool) {
    let mcp = Mcp::new(db.clone());
    let writer = mcp.token("home-bot", &[Scope::Write]).await;
    let reader = mcp.token("reader", &[Scope::Read]).await;
    let created = mcp
        .call(
            &writer,
            "upload_document",
            json!({"filename": "a.pdf", "content_base64": base64(b"%PDF-1.4 a"),
                   "description": "Original summary."}),
        )
        .await;
    let id = created["structuredContent"]["document_id"]
        .as_i64()
        .unwrap();

    let cases = [
        (
            &reader,
            json!({"document_id": id, "description": "New summary."}),
            "this token lacks the write scope".to_owned(),
        ),
        (
            &writer,
            json!({"document_id": 999_999, "description": "New summary."}),
            "document 999999 not found".to_owned(),
        ),
        (
            &writer,
            json!({"document_id": id}),
            "description is required: a short plain-text summary of the file".to_owned(),
        ),
        (
            &writer,
            json!({"document_id": id, "description": "\t \n"}),
            "description must not be blank".to_owned(),
        ),
        (
            &writer,
            json!({"document_id": id, "description": "é".repeat(2001)}),
            "description is 2001 characters long; the maximum is 2000".to_owned(),
        ),
    ];
    for (token, arguments, expected) in cases {
        let result = mcp.call(token, "set_description", arguments).await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(text(&result), expected);
    }

    let stored: String = sqlx::query_scalar("SELECT description FROM documents WHERE id = $1")
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, "Original summary.");
}

#[sqlx::test]
async fn upload_document_stores_an_email_with_its_description(db: PgPool) {
    let mcp = Mcp::with_real_extraction(db);
    let bot = mcp.token("mail-bot", &[Scope::Read, Scope::Write]).await;
    let created = mcp
        .call(
            &bot,
            "upload_document",
            json!({"filename": "bill.eml", "description": "March utility bill sent by email.",
                   "content_base64": base64(common::EML.as_bytes())}),
        )
        .await;
    assert_eq!(created["isError"], false, "{created}");
    assert_eq!(
        created["structuredContent"]["extraction_status"],
        "succeeded"
    );
    let id = created["structuredContent"]["document_id"]
        .as_i64()
        .unwrap();

    let result = mcp.call(&bot, "get_document", json!({"id": id})).await;
    let document = &result["structuredContent"];
    assert_eq!(document["mime"], "message/rfc822");
    assert_eq!(document["extraction_method"], "email");
    assert_eq!(document["description"], "March utility bill sent by email.");
    assert!(
        document["markdown"]
            .as_str()
            .unwrap()
            .contains("Amount due: 61.20"),
        "{document}"
    );
}

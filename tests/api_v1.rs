//! The REST API under `/api/v1` through the axum router: bearer-token
//! auth, the shared JSON error shape and every read endpoint against a
//! real Postgres with an in-memory search index and a fake extractor.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{DESCRIPTION, Harness};
use http_body_util::BodyExt;
use mission_control::description::Description;
use mission_control::http::router;
use mission_control::ingest::{Metadata, Upload};
use mission_control::records::{self, NewRecord};
use mission_control::tokens::{self, Scope};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

struct Api {
    db: PgPool,
    harness: Harness,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.bytes)))
    }

    fn header(&self, name: impl header::AsHeaderName) -> &str {
        self.headers
            .get(name)
            .map(|value| value.to_str().unwrap())
            .unwrap_or_default()
    }

    /// Asserts the v1 error shape and returns its code.
    fn error_code(&self) -> String {
        let body = self.json();
        let error = &body["error"];
        assert!(error["message"].is_string(), "{body}");
        assert_eq!(
            error.as_object().unwrap().len(),
            2,
            "only code and message: {body}"
        );
        error["code"].as_str().expect("error.code").to_owned()
    }
}

impl Api {
    fn new(db: PgPool) -> Self {
        let harness = Harness::basic(&db);
        Self { db, harness }
    }

    async fn token(&self, name: &str, scopes: &[Scope]) -> String {
        tokens::create(&self.db, name, scopes).await.unwrap()
    }

    async fn reader(&self) -> String {
        self.token("reader-bot", &[Scope::Read]).await
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = router(self.harness.state(&self.db, 4096))
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Reply {
            status,
            headers,
            bytes,
        }
    }

    async fn get(&self, token: Option<&str>, path: &str) -> Reply {
        let mut request = Request::get(path);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    /// Ingest `bytes` as `filename`; returns the document id.
    async fn add(&self, filename: &str, bytes: &[u8], metadata: Metadata) -> i64 {
        self.harness
            .ingestor
            .ingest(Upload {
                filename: filename.into(),
                bytes: bytes.to_vec(),
                description: Some(Description::parse(DESCRIPTION).unwrap()),
                metadata,
                source: "test-bot".into(),
                extra: serde_json::Map::new(),
            })
            .await
            .unwrap()
            .document_id
    }

    async fn add_records(&self, records: Value) {
        let records: Vec<NewRecord> = serde_json::from_value(records).unwrap();
        records::upsert(&self.db, self.harness.index.as_ref(), "test-bot", records)
            .await
            .unwrap();
    }
}

fn bill() -> Metadata {
    serde_json::from_value(json!({
        "title": "March power bill",
        "correspondent": "Example Utility",
        "doc_type": "bill",
        "doc_date": "2026-03-31",
        "amounts": [{"label": "due", "amount": "61.20", "currency": "CAD"}],
        "tags": ["power"]
    }))
    .unwrap()
}

#[sqlx::test]
async fn get_document_returns_metadata_text_records_and_page_url(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()).await;
    api.add_records(json!([{
        "kind": "bill", "external_id": "power-2026-03", "occurred_on": "2026-03-31",
        "amount": "61.20", "currency": "CAD", "document_id": id
    }]))
    .await;

    let reply = api
        .get(Some(&token), &format!("/api/v1/documents/{id}"))
        .await;

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json());
    let body = reply.json();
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
    assert_eq!(body["records"][0]["external_id"], "power-2026-03");
    assert!(
        body.get("file_ref").is_none(),
        "internal path is not exposed"
    );
}

#[sqlx::test]
async fn read_endpoints_reject_missing_bad_and_unscoped_tokens(db: PgPool) {
    let api = Api::new(db);
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()).await;
    let writer = api.token("writer-bot", &[Scope::Write]).await;
    let path = format!("/api/v1/documents/{id}");

    for token in [None, Some("mc_not_a_real_token")] {
        let reply = api.get(token, &path).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(reply.error_code(), "unauthorized");
        assert_eq!(reply.header(header::WWW_AUTHENTICATE), "Bearer");
    }

    let reply = api.get(Some(&writer), &path).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.error_code(), "forbidden");
}

#[sqlx::test]
async fn unknown_documents_and_paths_are_not_found(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;

    let reply = api.get(Some(&token), "/api/v1/documents/999999").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code(), "not_found");

    let reply = api.get(Some(&token), "/api/v1/no-such-endpoint").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code(), "not_found");

    let reply = api
        .get(Some(&token), "/api/v1/documents/not-a-number")
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.error_code(), "invalid_request");
}

fn transaction(external_id: &str, amount: &str) -> Value {
    json!({
        "kind": "transaction", "external_id": external_id, "occurred_on": "2026-02-10",
        "amount": amount, "currency": "CAD", "counterparty": "Example Cafe"
    })
}

fn dated(doc_type: &str, date: &str) -> Metadata {
    serde_json::from_value(json!({
        "doc_type": doc_type, "doc_date": date, "correspondent": "Example"
    }))
    .unwrap()
}

#[sqlx::test]
async fn search_finds_documents_and_records_with_the_mcp_filters(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;
    for (name, doc_type, date) in [
        ("power-jan.pdf", "bill", "2026-01-31"),
        ("power-feb.pdf", "bill", "2026-02-28"),
        ("bank-feb.pdf", "statement", "2026-02-28"),
    ] {
        api.add(name, name.as_bytes(), dated(doc_type, date)).await;
    }
    api.add_records(json!([
        transaction("tx-1", "-4.50"),
        transaction("tx-2", "-120.00")
    ]))
    .await;

    let everything = api.get(Some(&token), "/api/v1/search?query=example").await;
    assert_eq!(everything.status, StatusCode::OK);
    let found = everything.json();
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
        .await
        .json();
    let documents = bills["documents"].as_array().unwrap();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["original_filename"], "power-feb.pdf");
    assert_eq!(bills["records"], json!([]));

    let big = api
        .get(
            Some(&token),
            "/api/v1/search?query=cafe&amount_max=-100&target=records",
        )
        .await
        .json();
    let records = big["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["external_id"], "tx-2");

    let limited = api.get(Some(&token), "/api/v1/search?limit=1").await.json();
    assert_eq!(limited["documents"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn search_rejects_bad_parameters(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;
    for query in [
        "date_from=yesterday",
        "target=everything",
        "amount_min=lots",
        "limit=-1",
        "sql=select+1",
    ] {
        let reply = api
            .get(Some(&token), &format!("/api/v1/search?{query}"))
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(reply.error_code(), "invalid_request", "{query}");
    }
    let reply = api.get(None, "/api/v1/search").await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[sqlx::test]
async fn download_streams_the_original_with_name_type_length_and_hash(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;
    let bytes = b"%PDF-1.4 relev\xc3\xa9 de mars";
    let id = api.add("Relevé mars.pdf", bytes, bill()).await;

    let reply = api
        .get(Some(&token), &format!("/api/v1/documents/{id}/file"))
        .await;

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.bytes, bytes);
    assert_eq!(reply.header(header::CONTENT_TYPE), "application/pdf");
    assert_eq!(
        reply.header(header::CONTENT_LENGTH),
        bytes.len().to_string()
    );
    assert_eq!(
        reply.header(header::CONTENT_DISPOSITION),
        "attachment; filename=\"Relev_ mars.pdf\"; filename*=UTF-8''Relev%C3%A9%20mars.pdf"
    );
    assert_eq!(reply.header("x-content-sha256"), sha256_hex(bytes));
    assert_eq!(reply.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
}

#[sqlx::test]
async fn download_errors_tell_unknown_documents_from_lost_files(db: PgPool) {
    let api = Api::new(db);
    let token = api.reader().await;
    let id = api.add("march.pdf", b"%PDF-1.4 march", bill()).await;
    let path = format!("/api/v1/documents/{id}/file");

    assert_eq!(api.get(None, &path).await.status, StatusCode::UNAUTHORIZED);

    let reply = api.get(Some(&token), "/api/v1/documents/999999/file").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(reply.error_code(), "not_found");

    let root = api.harness.originals.path().to_owned();
    for shard in std::fs::read_dir(&root).unwrap() {
        let shard = shard.unwrap().path();
        if shard.is_dir() && !shard.ends_with(".tmp") {
            std::fs::remove_dir_all(shard).unwrap();
        }
    }
    let reply = api.get(Some(&token), &path).await;
    assert_eq!(reply.status, StatusCode::GONE);
    assert_eq!(reply.error_code(), "original_missing");
    let message = reply.json()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!message.contains(root.to_str().unwrap()), "{message}");
    assert!(!message.contains('/'), "no paths: {message}");
}

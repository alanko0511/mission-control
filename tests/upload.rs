//! The bot document API through the router (tower `oneshot`): bearer-token
//! auth and scopes, multipart upload, metadata and original download.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::Harness;
use http_body_util::BodyExt;
use mission_control::http::router;
use mission_control::tokens::{self, Scope};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

const BOUNDARY: &str = "test-boundary-7MA4YWxkTrZu0gW";
const MAX_UPLOAD: usize = 4096;

/// A multipart body: text fields, then optionally a file.
fn multipart(fields: &[(&str, &str)], file: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((filename, bytes)) = file {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

struct Api {
    db: PgPool,
    harness: Harness,
}

struct Reply {
    status: StatusCode,
    headers: header::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&self.body)))
    }
}

impl Api {
    fn new(db: PgPool) -> Self {
        let harness = Harness::basic(&db);
        Self { db, harness }
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        let response = router(self.harness.state(&self.db, MAX_UPLOAD))
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

    async fn upload(&self, token: Option<&str>, body: Vec<u8>) -> Reply {
        let mut request = Request::post("/api/documents").header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        );
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.send(request.body(Body::from(body)).unwrap()).await
    }

    async fn get(&self, token: &str, path: &str) -> Reply {
        let request = Request::get(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        self.send(request).await
    }

    async fn token(&self, name: &str, scopes: &[Scope]) -> String {
        tokens::create(&self.db, name, scopes).await.unwrap()
    }
}

fn simple_upload() -> Vec<u8> {
    multipart(&[], Some(("bill.pdf", b"%PDF-1.4 bill")))
}

#[sqlx::test]
async fn upload_requires_a_valid_write_token(db: PgPool) {
    let api = Api::new(db.clone());

    let missing = api.upload(None, simple_upload()).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(missing.headers[header::WWW_AUTHENTICATE], "Bearer");

    let unknown = api.upload(Some(&tokens::generate()), simple_upload()).await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);

    let garbage = api.upload(Some("not-a-token"), simple_upload()).await;
    assert_eq!(garbage.status, StatusCode::UNAUTHORIZED);

    let reader = api.token("reader-bot", &[Scope::Read]).await;
    let forbidden = api.upload(Some(&reader), simple_upload()).await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert_eq!(forbidden.json()["error"], "token lacks the write scope");

    let writer = api.token("writer-bot", &[Scope::Write]).await;
    tokens::revoke(&db, "writer-bot").await.unwrap();
    let revoked = api.upload(Some(&writer), simple_upload()).await;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[sqlx::test]
async fn upload_with_metadata_then_duplicate(db: PgPool) {
    let api = Api::new(db.clone());
    let token = api.token("finance-bot", &[Scope::Read, Scope::Write]).await;
    let body = multipart(
        &[
            ("correspondent", "Example Bank"),
            ("doc_type", "statement"),
            ("doc_date", "2026-02-28"),
            ("owner", "Owner A"),
            (
                "amounts",
                r#"[{"label": "closing", "amount": "1200.00", "currency": "CAD"}]"#,
            ),
            ("tags", "bank, monthly"),
            ("tags", "2026"),
        ],
        Some(("Feb statement.pdf", b"%PDF-1.4 february")),
    );

    let created = api.upload(Some(&token), body.clone()).await;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.json());
    let json = created.json();
    assert_eq!(json["duplicate"], false);
    let document = &json["document"];
    assert_eq!(document["correspondent"], "Example Bank");
    assert_eq!(document["doc_type"], "statement");
    assert_eq!(document["doc_date"], "2026-02-28");
    assert_eq!(document["owner"], "Owner A");
    assert_eq!(
        document["tags"],
        serde_json::json!(["bank", "monthly", "2026"])
    );
    assert_eq!(document["amounts"][0]["amount"], "1200.00");
    assert_eq!(document["original_filename"], "Feb statement.pdf");
    assert_eq!(document["source"], "finance-bot");
    assert_eq!(document["extra"]["uploaded_by"], "finance-bot");
    assert_eq!(document["extraction_status"], "succeeded");
    assert!(
        document.get("file_ref").is_none(),
        "internal path is not exposed"
    );

    let again = api.upload(Some(&token), body).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()["duplicate"], true);
    assert_eq!(again.json()["document"]["id"], document["id"]);

    let last_used: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE name = 'finance-bot'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(last_used.is_some());
}

#[sqlx::test]
async fn source_bot_overrides_the_source(db: PgPool) {
    let api = Api::new(db);
    let token = api.token("relay-bot", &[Scope::Write]).await;
    let body = multipart(
        &[("source_bot", "mail-bot")],
        Some(("a.pdf", b"%PDF-1.4 relayed")),
    );
    let reply = api.upload(Some(&token), body).await;
    assert_eq!(reply.status, StatusCode::CREATED);
    assert_eq!(reply.json()["document"]["source"], "mail-bot");
    assert_eq!(
        reply.json()["document"]["extra"]["uploaded_by"],
        "relay-bot"
    );
}

#[sqlx::test]
async fn bad_uploads_are_400_or_413(db: PgPool) {
    let api = Api::new(db);
    let token = api.token("bot", &[Scope::Write]).await;
    let file = Some(("a.pdf", b"%PDF-1.4 x".as_slice()));

    let cases = [
        multipart(&[("correspondent", "x")], None),
        multipart(&[("doc_date", "31/12/2026")], file),
        multipart(&[("amounts", "not json")], file),
        multipart(
            &[("amounts", r#"[{"amount": "1,00", "currency": "CAD"}]"#)],
            file,
        ),
        multipart(&[("colour", "blue")], file),
        multipart(&[], Some(("empty.pdf", b""))),
    ];
    for body in cases {
        let reply = api.upload(Some(&token), body).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{:?}", reply.json());
        assert!(reply.json()["error"].is_string());
    }

    let mut two_files = multipart(&[], file);
    two_files.truncate(two_files.len() - format!("--{BOUNDARY}--\r\n").len());
    two_files.extend_from_slice(&multipart(&[], file));
    let reply = api.upload(Some(&token), two_files).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    let too_big = multipart(&[], Some(("big.pdf", &vec![b'x'; MAX_UPLOAD * 20])));
    let reply = api.upload(Some(&token), too_big).await;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test]
async fn documents_and_originals_need_the_read_scope(db: PgPool) {
    let api = Api::new(db);
    let writer = api.token("writer", &[Scope::Write]).await;
    let reader = api.token("reader", &[Scope::Read]).await;
    let bytes = b"%PDF-1.4 original bytes";
    let created = api
        .upload(Some(&writer), multipart(&[], Some(("Relevé.pdf", bytes))))
        .await;
    let id = created.json()["document"]["id"].as_i64().unwrap();

    let path = format!("/api/documents/{id}");
    assert_eq!(api.get(&writer, &path).await.status, StatusCode::FORBIDDEN);

    let document = api.get(&reader, &path).await;
    assert_eq!(document.status, StatusCode::OK);
    assert_eq!(
        document.json()["markdown"],
        format!("extracted {} bytes", bytes.len())
    );

    let original = api.get(&reader, &format!("{path}/original")).await;
    assert_eq!(original.status, StatusCode::OK);
    assert_eq!(original.body, bytes);
    assert_eq!(original.headers[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(original.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(
        original.headers[header::CONTENT_DISPOSITION],
        "inline; filename=\"Relev_.pdf\"; filename*=UTF-8''Relev%C3%A9.pdf"
    );

    let missing = api.get(&reader, "/api/documents/999999").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let missing = api.get(&reader, "/api/documents/999999/original").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn the_bearer_scheme_is_case_insensitive_and_required(db: PgPool) {
    let api = Api::new(db);
    let reader = api.token("reader", &[Scope::Read]).await;
    let with_header = |value: String| {
        Request::get("/api/documents/1")
            .header(header::AUTHORIZATION, value)
            .body(Body::empty())
            .unwrap()
    };

    // Authenticated (the document does not exist, so 404 rather than 401).
    for value in [format!("bearer {reader}"), format!("  BEARER   {reader} ")] {
        let reply = api.send(with_header(value.clone())).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{value:?}");
    }
    for value in [
        format!("Basic {reader}"),
        format!("Token {reader}"),
        reader.clone(),
        "Bearer".to_owned(),
    ] {
        let reply = api.send(with_header(value.clone())).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{value:?}");
    }
}

#[sqlx::test]
async fn internal_errors_do_not_leak_details(db: PgPool) {
    let api = Api::new(db.clone());
    let writer = api.token("writer", &[Scope::Write]).await;
    let reader = api.token("reader", &[Scope::Read]).await;
    let created = api.upload(Some(&writer), simple_upload()).await;
    let id = created.json()["document"]["id"].as_i64().unwrap();

    // The original vanished from the store (e.g. the share is not mounted).
    std::fs::remove_dir_all(api.harness.originals.path()).unwrap();
    let reply = api
        .get(&reader, &format!("/api/documents/{id}/original"))
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reply.json(), serde_json::json!({"error": "internal error"}));
}

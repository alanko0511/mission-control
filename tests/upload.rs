//! The bot document API through the router (tower `oneshot`): bearer-token
//! auth and scopes, multipart upload, metadata and original download.

use anyhow::Context;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use mission_control::description::DescriptionError;
use mission_control::http::router;
use mission_control::ingest::{Metadata, Origin, Upload};
use mission_control::search::{MemoryIndex, SearchIndex, SearchRequest};
use mission_control::tokens::{self, Scope};
use serde_json::{Value, json};
use sqlx::PgPool;
use test_support::{BOUNDARY, DESCRIPTION, Harness, multipart};
use tower::ServiceExt;

const MAX_UPLOAD: usize = 4096;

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
    fn json(&self) -> anyhow::Result<Value> {
        serde_json::from_slice(&self.body)
            .with_context(|| format!("not JSON: {}", String::from_utf8_lossy(&self.body)))
    }
}

impl Api {
    fn new(db: PgPool) -> anyhow::Result<Self> {
        let harness = Harness::basic(&db)?;
        Ok(Self { db, harness })
    }

    fn with_real_extraction(db: PgPool) -> anyhow::Result<Self> {
        let harness = Harness::new(&db, test_support::local_extractor(), MemoryIndex::default())?;
        Ok(Self { db, harness })
    }

    fn with_index(db: PgPool, index: MemoryIndex) -> anyhow::Result<Self> {
        let harness = Harness::new(&db, test_support::ok_extractor(), index)?;
        Ok(Self { db, harness })
    }

    async fn send(&self, request: Request<Body>) -> anyhow::Result<Reply> {
        let response = router(self.harness.state(&self.db, MAX_UPLOAD))
            .oneshot(request)
            .await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await?.to_bytes().to_vec();
        Ok(Reply {
            status,
            headers,
            body,
        })
    }

    async fn upload(&self, token: Option<&str>, body: Vec<u8>) -> anyhow::Result<Reply> {
        let mut request = Request::post("/api/documents").header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        );
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.send(request.body(Body::from(body))?).await
    }

    async fn get(&self, token: &str, path: &str) -> anyhow::Result<Reply> {
        let request = Request::get(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())?;
        self.send(request).await
    }

    /// `PATCH {path}` with a JSON body (sent as-is).
    async fn patch(&self, token: Option<&str>, path: &str, body: &str) -> anyhow::Result<Reply> {
        let mut request = Request::patch(path).header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.send(request.body(Body::from(body.to_owned()))?).await
    }

    async fn token(&self, name: &str, scopes: &[Scope]) -> anyhow::Result<String> {
        Ok(tokens::create(&self.db, name, scopes).await?)
    }
}

fn simple_upload() -> Vec<u8> {
    multipart(
        &[("description", DESCRIPTION)],
        Some(("bill.pdf", b"%PDF-1.4 bill")),
    )
}

#[sqlx::test]
async fn upload_requires_a_valid_write_token(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;

    let missing = api.upload(None, simple_upload()).await?;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(missing.headers[header::WWW_AUTHENTICATE], "Bearer");

    let unknown = api
        .upload(Some(&tokens::generate()?), simple_upload())
        .await?;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);

    let garbage = api.upload(Some("not-a-token"), simple_upload()).await?;
    assert_eq!(garbage.status, StatusCode::UNAUTHORIZED);

    let reader = api.token("reader-bot", &[Scope::Read]).await?;
    let forbidden = api.upload(Some(&reader), simple_upload()).await?;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert_eq!(forbidden.json()?["error"], "token lacks the write scope");

    let writer = api.token("writer-bot", &[Scope::Write]).await?;
    tokens::revoke(&db, "writer-bot").await.unwrap();
    let revoked = api.upload(Some(&writer), simple_upload()).await?;
    assert_eq!(revoked.status, StatusCode::UNAUTHORIZED);

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test]
async fn upload_with_metadata_then_duplicate(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api
        .token("finance-bot", &[Scope::Read, Scope::Write])
        .await?;
    let body = multipart(
        &[
            ("description", DESCRIPTION),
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

    let created = api.upload(Some(&token), body.clone()).await?;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.json()?);
    let json = created.json()?;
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

    let again = api.upload(Some(&token), body).await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()?["duplicate"], true);
    assert_eq!(again.json()?["document"]["id"], document["id"]);

    let last_used: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE name = 'finance-bot'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert!(last_used.is_some());
    Ok(())
}

#[sqlx::test]
async fn source_bot_overrides_the_source(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("relay-bot", &[Scope::Write]).await?;
    let body = multipart(
        &[("description", DESCRIPTION), ("source_bot", "mail-bot")],
        Some(("a.pdf", b"%PDF-1.4 relayed")),
    );
    let reply = api.upload(Some(&token), body).await?;
    assert_eq!(reply.status, StatusCode::CREATED);
    assert_eq!(reply.json()?["document"]["source"], "mail-bot");
    assert_eq!(
        reply.json()?["document"]["extra"]["uploaded_by"],
        "relay-bot"
    );
    Ok(())
}

#[sqlx::test]
async fn bad_uploads_are_400_or_413(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let file = Some(("a.pdf", b"%PDF-1.4 x".as_slice()));

    let cases = [
        multipart(
            &[("description", DESCRIPTION), ("correspondent", "x")],
            None,
        ),
        multipart(
            &[("description", DESCRIPTION), ("doc_date", "31/12/2026")],
            file,
        ),
        multipart(
            &[("description", DESCRIPTION), ("amounts", "not json")],
            file,
        ),
        multipart(
            &[
                ("description", DESCRIPTION),
                ("amounts", r#"[{"amount": "1,00", "currency": "CAD"}]"#),
            ],
            file,
        ),
        multipart(&[("description", DESCRIPTION), ("colour", "blue")], file),
        multipart(&[("description", DESCRIPTION)], Some(("empty.pdf", b""))),
    ];
    for body in cases {
        let reply = api.upload(Some(&token), body).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{:?}", reply.json()?);
        assert!(reply.json()?["error"].is_string());
    }

    let mut two_files = multipart(&[("description", DESCRIPTION)], file);
    two_files.truncate(two_files.len() - format!("--{BOUNDARY}--\r\n").len());
    two_files.extend_from_slice(&multipart(&[("description", DESCRIPTION)], file));
    let reply = api.upload(Some(&token), two_files).await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    let too_big = multipart(
        &[("description", DESCRIPTION)],
        Some(("big.pdf", &vec![b'x'; MAX_UPLOAD * 20])),
    );
    let reply = api.upload(Some(&token), too_big).await?;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    Ok(())
}

#[sqlx::test]
async fn documents_and_originals_need_the_read_scope(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let writer = api.token("writer", &[Scope::Write]).await?;
    let reader = api.token("reader", &[Scope::Read]).await?;
    let bytes = b"%PDF-1.4 original bytes";
    let created = api
        .upload(
            Some(&writer),
            multipart(&[("description", DESCRIPTION)], Some(("Relevé.pdf", bytes))),
        )
        .await?;
    let id = created.json()?["document"]["id"].as_i64().unwrap();

    let path = format!("/api/documents/{id}");
    assert_eq!(api.get(&writer, &path).await?.status, StatusCode::FORBIDDEN);

    let document = api.get(&reader, &path).await?;
    assert_eq!(document.status, StatusCode::OK);
    assert_eq!(
        document.json()?["markdown"],
        format!("extracted {} bytes", bytes.len())
    );

    let original = api.get(&reader, &format!("{path}/original")).await?;
    assert_eq!(original.status, StatusCode::OK);
    assert_eq!(original.body, bytes);
    assert_eq!(original.headers[header::CONTENT_TYPE], "application/pdf");
    assert_eq!(original.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(
        original.headers[header::CONTENT_DISPOSITION],
        "inline; filename=\"Relev_.pdf\"; filename*=UTF-8''Relev%C3%A9.pdf"
    );

    let missing = api.get(&reader, "/api/documents/999999").await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let missing = api.get(&reader, "/api/documents/999999/original").await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[sqlx::test]
async fn the_bearer_scheme_is_case_insensitive_and_required(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let reader = api.token("reader", &[Scope::Read]).await?;
    let with_header = |value: String| {
        Request::get("/api/documents/1")
            .header(header::AUTHORIZATION, value)
            .body(Body::empty())
            .unwrap()
    };

    // Authenticated (the document does not exist, so 404 rather than 401).
    for value in [format!("bearer {reader}"), format!("  BEARER   {reader} ")] {
        let reply = api.send(with_header(value.clone())).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{value:?}");
    }
    for value in [
        format!("Basic {reader}"),
        format!("Token {reader}"),
        reader.clone(),
        "Bearer".to_owned(),
    ] {
        let reply = api.send(with_header(value.clone())).await?;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{value:?}");
    }
    Ok(())
}

#[sqlx::test]
async fn internal_errors_do_not_leak_details(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let writer = api.token("writer", &[Scope::Write]).await?;
    let reader = api.token("reader", &[Scope::Read]).await?;
    let created = api.upload(Some(&writer), simple_upload()).await?;
    let id = created.json()?["document"]["id"].as_i64().unwrap();

    // The original vanished from the store (e.g. the share is not mounted).
    std::fs::remove_dir_all(api.harness.originals.path()).unwrap();
    let reply = api
        .get(&reader, &format!("/api/documents/{id}/original"))
        .await?;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        reply.json()?,
        serde_json::json!({"error": "internal error"})
    );
    Ok(())
}

#[sqlx::test]
async fn a_file_one_byte_over_the_limit_is_413(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;

    let at_limit = multipart(
        &[("description", DESCRIPTION)],
        Some(("max.bin", &vec![b'x'; MAX_UPLOAD])),
    );
    assert_eq!(
        api.upload(Some(&token), at_limit).await?.status,
        StatusCode::CREATED
    );

    let over = multipart(
        &[("description", DESCRIPTION)],
        Some(("over.bin", &vec![b'y'; MAX_UPLOAD + 1])),
    );
    let reply = api.upload(Some(&token), over).await?;
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(reply.json()?["error"].is_string());
    Ok(())
}

#[sqlx::test]
async fn upload_requires_a_valid_description(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db.clone())?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let file = Some(("a.pdf", b"%PDF-1.4 x".as_slice()));
    let too_long = "a".repeat(2001);

    let cases = [
        (
            multipart(&[("title", "No description")], file),
            "description is required: a short plain-text summary of the file",
        ),
        (
            multipart(&[("description", " \r\n\t ")], file),
            "description must not be blank",
        ),
        (
            multipart(&[("description", &too_long)], file),
            "description is 2001 characters long; the maximum is 2000",
        ),
    ];
    for (body, error) in cases {
        let reply = api.upload(Some(&token), body).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{:?}", reply.json()?);
        assert_eq!(reply.json()?["error"], error);
    }

    // Several broken rules: one error string naming all of them, in order.
    let body = multipart(
        &[
            ("description", &too_long),
            ("amounts", r#"[{"amount": "12,50", "currency": "CAD"}]"#),
        ],
        file,
    );
    let reply = api.upload(Some(&token), body).await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.json()?,
        json!({"error": "description is 2001 characters long; the maximum is 2000; \
                         amount \"12,50\" is not a decimal number like \"-12.50\""})
    );

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM documents")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    Ok(())
}

#[sqlx::test]
async fn the_description_is_stored_trimmed_and_returned(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Read, Scope::Write]).await?;
    let body = multipart(
        &[("description", "  March power bill for the house.\n")],
        Some(("bill.pdf", b"%PDF-1.4 march")),
    );

    let created = api.upload(Some(&token), body).await?;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.json()?);
    assert_eq!(
        created.json()?["document"]["description"],
        "March power bill for the house."
    );

    let id = created.json()?["document"]["id"].as_i64().unwrap();
    let fetched = api.get(&token, &format!("/api/documents/{id}")).await?;
    assert_eq!(
        fetched.json()?["description"],
        "March power bill for the house."
    );
    Ok(())
}

#[sqlx::test]
async fn a_description_of_exactly_2000_characters_is_accepted(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let longest = "é".repeat(2000);
    let body = multipart(&[("description", &longest)], Some(("a.pdf", b"%PDF-1.4 y")));

    let created = api.upload(Some(&token), body).await?;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.json()?);
    assert_eq!(created.json()?["document"]["description"], longest);
    Ok(())
}

#[sqlx::test]
async fn a_document_without_a_description_returns_null(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let reader = api.token("reader", &[Scope::Read]).await?;
    // Like an inbox drop, or a document stored before descriptions existed.
    let ingested = api
        .harness
        .ingestor
        .ingest(Upload {
            filename: "scan.pdf".into(),
            bytes: b"%PDF-1.4 scan".to_vec(),
            description: Err(DescriptionError::Missing),
            metadata: Metadata::default(),
            origin: Origin::Inbox,
            source: "inbox".into(),
            extra: serde_json::Map::new(),
        })
        .await
        .unwrap();

    let document = api
        .get(&reader, &format!("/api/documents/{}", ingested.document_id))
        .await?
        .json()?;
    assert_eq!(document.get("description"), Some(&Value::Null));
    Ok(())
}

/// A duplicate upload with a new description replaces the stored one (and
/// re-indexes it); one without a description keeps the stored one.
#[sqlx::test]
async fn a_duplicate_upload_replaces_the_description_only_when_it_has_one(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let file = Some(("bill.pdf", b"%PDF-1.4 same bytes".as_slice()));
    let first = api
        .upload(
            Some(&token),
            multipart(&[("description", "Water bill for March.")], file),
        )
        .await?;
    assert_eq!(first.status, StatusCode::CREATED);

    let again = api
        .upload(
            Some(&token),
            multipart(&[("description", "Electricity bill for April.")], file),
        )
        .await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json()?["duplicate"], true);
    assert_eq!(
        again.json()?["document"]["id"],
        first.json()?["document"]["id"]
    );
    assert_eq!(
        again.json()?["document"]["description"],
        "Electricity bill for April."
    );
    let search = |q: &'static str| {
        let index = api.harness.index.clone();
        async move { index.search(&SearchRequest::new(q)).await }
    };
    assert_eq!(search("electricity").await.unwrap().documents.len(), 1);
    assert_eq!(search("water").await.unwrap().documents.len(), 0);

    // A duplicate needs no description: without one (missing or blank) the
    // stored description is kept. A malformed one is still refused.
    for fields in [vec![], vec![("description", " ")]] {
        let kept = api.upload(Some(&token), multipart(&fields, file)).await?;
        assert_eq!(kept.status, StatusCode::OK);
        assert_eq!(
            kept.json()?["document"]["description"],
            "Electricity bill for April."
        );
    }
    let too_long = api
        .upload(
            Some(&token),
            multipart(&[("description", &"a".repeat(2001))], file),
        )
        .await?;
    assert_eq!(too_long.status, StatusCode::BAD_REQUEST);
    Ok(())
}

#[sqlx::test]
async fn a_duplicate_upload_fills_a_missing_description(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let bytes = b"%PDF-1.4 dropped in the inbox";
    let stored = api
        .harness
        .ingestor
        .ingest(Upload {
            filename: "scan.pdf".into(),
            bytes: bytes.to_vec(),
            description: Err(DescriptionError::Missing),
            metadata: Metadata::default(),
            origin: Origin::Inbox,
            source: "inbox".into(),
            extra: serde_json::Map::new(),
        })
        .await
        .unwrap();

    let again = api
        .upload(
            Some(&token),
            multipart(
                &[("description", "Home insurance renewal notice.")],
                Some(("renewal.pdf", bytes)),
            ),
        )
        .await?;
    assert_eq!(again.status, StatusCode::OK, "{:?}", again.json()?);
    assert_eq!(again.json()?["duplicate"], true);
    assert_eq!(again.json()?["document"]["id"], stored.document_id);
    assert_eq!(
        again.json()?["document"]["description"],
        "Home insurance renewal notice."
    );
    // Re-indexed, so the new description is searchable.
    let found = api
        .harness
        .index
        .search(&SearchRequest::new("insurance renewal"))
        .await
        .unwrap();
    assert_eq!(found.documents.len(), 1);
    Ok(())
}

/// Upload a small file described as `description`; returns its id.
async fn uploaded(api: &Api, token: &str, description: &str) -> anyhow::Result<i64> {
    let body = multipart(
        &[("description", description)],
        Some(("letter.pdf", b"%PDF-1.4 letter")),
    );
    let reply = api.upload(Some(token), body).await?;
    assert_eq!(reply.status, StatusCode::CREATED, "{:?}", reply.json()?);
    reply.json()?["document"]["id"]
        .as_i64()
        .context("no document.id")
}

#[sqlx::test]
async fn patch_sets_the_description_and_reindexes(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let bot = api.token("bot", &[Scope::Read, Scope::Write]).await?;
    let id = uploaded(&api, &bot, "A letter.").await?;
    let path = format!("/api/documents/{id}");

    let reply = api
        .patch(
            Some(&bot),
            &path,
            r#"{"description": "  Letter from the school about the field trip.  "}"#,
        )
        .await?;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.json()?);
    assert_eq!(reply.json()?["id"], id);
    assert_eq!(
        reply.json()?["description"],
        "Letter from the school about the field trip."
    );

    let fetched = api.get(&bot, &path).await?;
    assert_eq!(
        fetched.json()?["description"],
        "Letter from the school about the field trip."
    );
    let found = api
        .harness
        .index
        .search(&SearchRequest::new("field trip"))
        .await
        .unwrap();
    assert_eq!(found.documents.len(), 1);
    Ok(())
}

#[sqlx::test]
async fn patch_needs_a_write_token(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let writer = api.token("writer", &[Scope::Write]).await?;
    let reader = api.token("reader", &[Scope::Read]).await?;
    let id = uploaded(&api, &writer, "A letter.").await?;
    let path = format!("/api/documents/{id}");
    let body = r#"{"description": "Changed."}"#;

    let missing = api.patch(None, &path, body).await?;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    let forbidden = api.patch(Some(&reader), &path, body).await?;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
    assert_eq!(forbidden.json()?["error"], "token lacks the write scope");

    let unknown = api
        .patch(Some(&writer), "/api/documents/999999", body)
        .await?;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.json()?["error"], "not found");
    Ok(())
}

#[sqlx::test]
async fn patch_rejects_invalid_descriptions(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let bot = api.token("bot", &[Scope::Read, Scope::Write]).await?;
    let id = uploaded(&api, &bot, "Original summary.").await?;
    let path = format!("/api/documents/{id}");
    let too_long = format!(r#"{{"description": "{}"}}"#, "a".repeat(2001));

    let cases = [
        (
            "{}",
            "description is required: a short plain-text summary of the file",
        ),
        (
            r#"{"description": null}"#,
            "description is required: a short plain-text summary of the file",
        ),
        (
            r#"{"description": " \n "}"#,
            "description must not be blank",
        ),
        (
            too_long.as_str(),
            "description is 2001 characters long; the maximum is 2000",
        ),
    ];
    for (body, error) in cases {
        let reply = api.patch(Some(&bot), &path, body).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(reply.json()?["error"], error, "{body}");
    }
    for body in ["not json", r#"{"description": 5}"#, r#"{"title": "x"}"#] {
        let reply = api.patch(Some(&bot), &path, body).await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
        assert!(reply.json()?["error"].is_string(), "{body}");
    }

    let fetched = api.get(&bot, &path).await?;
    assert_eq!(fetched.json()?["description"], "Original summary.");
    Ok(())
}

#[sqlx::test]
async fn patch_succeeds_when_the_search_index_is_down(db: PgPool) -> anyhow::Result<()> {
    let api = Api::with_index(db, MemoryIndex::failing())?;
    let bot = api.token("bot", &[Scope::Read, Scope::Write]).await?;
    let id = uploaded(&api, &bot, "A letter.").await?;

    let reply = api
        .patch(
            Some(&bot),
            &format!("/api/documents/{id}"),
            r#"{"description": "Saved in Postgres anyway."}"#,
        )
        .await?;
    assert_eq!(reply.status, StatusCode::OK, "{:?}", reply.json()?);
    assert_eq!(reply.json()?["description"], "Saved in Postgres anyway.");
    Ok(())
}

#[sqlx::test]
async fn an_email_upload_is_stored_as_an_email_with_its_description(
    db: PgPool,
) -> anyhow::Result<()> {
    let api = Api::with_real_extraction(db)?;
    let token = api.token("mail-bot", &[Scope::Read, Scope::Write]).await?;
    let body = multipart(
        &[("description", "March utility bill sent by email.")],
        Some(("bill.eml", test_support::EML.as_bytes())),
    );

    let created = api.upload(Some(&token), body).await?;
    assert_eq!(created.status, StatusCode::CREATED, "{:?}", created.json()?);
    let id = created.json()?["document"]["id"].as_i64().unwrap();
    let fetched = api
        .get(&token, &format!("/api/documents/{id}"))
        .await?
        .json()?;
    assert_eq!(fetched["mime"], "message/rfc822");
    assert_eq!(fetched["extraction_method"], "email");
    assert_eq!(fetched["extraction_status"], "succeeded");
    assert_eq!(fetched["description"], "March utility bill sent by email.");
    let indexed = api.harness.index.documents();
    assert_eq!(
        indexed[0].description.as_deref(),
        Some("March utility bill sent by email.")
    );
    assert!(indexed[0].markdown.as_deref().unwrap().contains("61.20"));
    Ok(())
}

/// The older endpoint enforces the same rules, in its own error shape.
#[sqlx::test]
async fn upload_requires_amounts_for_bills(db: PgPool) -> anyhow::Result<()> {
    let api = Api::new(db)?;
    let token = api.token("bot", &[Scope::Write]).await?;
    let reply = api
        .upload(
            Some(&token),
            multipart(
                &[("description", DESCRIPTION), ("doc_type", "invoice")],
                Some(("a.pdf", b"%PDF-1.4 invoice")),
            ),
        )
        .await?;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.json()?["error"],
        r#"doc_type "invoice" needs at least one amount, e.g. amounts [{"label": "total", "amount": "42.50", "currency": "CAD"}]"#
    );
    Ok(())
}

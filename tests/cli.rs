//! Startup wiring: the app `serve` builds from a configuration.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{BOUNDARY, DESCRIPTION, multipart};
use mission_control::cli;
use mission_control::config::Config;
use mission_control::http::router;
use mission_control::search::MemoryIndex;
use mission_control::tokens::{self, Scope};
use sqlx::PgPool;
use tower::ServiceExt;

fn config(originals: &std::path::Path) -> Config {
    let originals = originals.to_str().unwrap().to_owned();
    Config::from_lookup(|key| match key {
        "DATABASE_URL" => Some("postgres://unused.example.com/db".into()),
        "ORIGINALS_DIR" => Some(originals.clone()),
        "MAX_UPLOAD_BYTES" => Some("1000".into()),
        _ => None,
    })
    .unwrap()
}

fn upload(token: &str, bytes: &[u8]) -> Request<Body> {
    Request::post("/api/documents")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(multipart(
            &[("description", DESCRIPTION)],
            Some(("note.txt", bytes)),
        )))
        .unwrap()
}

#[sqlx::test]
async fn serve_wiring_uses_the_configured_store_and_upload_limit(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let originals = root.path().join("not-yet").join("originals");
    let state = cli::app_state(
        &config(&originals),
        db.clone(),
        Arc::new(MemoryIndex::default()),
    )
    .await
    .unwrap();
    assert!(originals.is_dir(), "ORIGINALS_DIR is created");

    let token = tokens::create(&db, "wiring-bot", &[Scope::Write])
        .await
        .unwrap();
    let app = router(state);

    let stored = app.clone().oneshot(upload(&token, b"hello")).await.unwrap();
    assert_eq!(stored.status(), StatusCode::CREATED);
    let shards: Vec<_> = std::fs::read_dir(&originals)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name != ".tmp")
        .collect();
    assert_eq!(shards.len(), 1, "the original lands in ORIGINALS_DIR");

    let too_big = app.oneshot(upload(&token, &[b'x'; 1001])).await.unwrap();
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test]
async fn serve_wiring_turns_on_ui_basic_auth(db: PgPool) {
    let root = tempfile::tempdir().unwrap();
    let originals = root.path().to_str().unwrap().to_owned();
    let config = Config::from_lookup(|key| match key {
        "DATABASE_URL" => Some("postgres://unused.example.com/db".into()),
        "ORIGINALS_DIR" => Some(originals.clone()),
        "UI_BASIC_AUTH_USER" => Some("operator".into()),
        "UI_BASIC_AUTH_PASSWORD" => Some("example-password".into()),
        _ => None,
    })
    .unwrap();
    let state = cli::app_state(&config, db, Arc::new(MemoryIndex::default()))
        .await
        .unwrap();
    let response = router(state)
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

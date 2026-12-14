//! Liveness and readiness endpoints.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use mission_control::http::{AppState, router};
use mission_control::search::Search;
use sqlx::PgPool;
use tower::ServiceExt;

/// Nothing listens on the discard port, so Meilisearch looks down.
fn unreachable_search() -> Search {
    Search::new("http://127.0.0.1:9", None::<&str>).unwrap()
}

async fn get(state: AppState, path: &str) -> (StatusCode, String) {
    let response = router(state)
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[sqlx::test]
async fn healthz_is_always_ok(db: PgPool) {
    let state = AppState {
        db,
        search: unreachable_search(),
    };
    assert_eq!(
        get(state, "/healthz").await,
        (StatusCode::OK, "ok".to_owned())
    );
}

#[sqlx::test]
async fn readyz_reports_each_dependency(db: PgPool) {
    let state = AppState {
        db,
        search: unreachable_search(),
    };
    let (status, body) = get(state, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "postgres": "ok", "meilisearch": "unavailable" })
    );
}

#[sqlx::test]
async fn readyz_fails_when_postgres_is_gone(db: PgPool) {
    db.close().await;
    let state = AppState {
        db,
        search: unreachable_search(),
    };
    let (status, body) = get(state, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains(r#""postgres":"unavailable""#), "{body}");
}

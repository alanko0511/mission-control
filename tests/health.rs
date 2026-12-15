//! Liveness and readiness endpoints.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use mission_control::healthcheck;
use mission_control::http::{AppState, router};
use mission_control::search::{Meili, MemoryIndex};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use test_support::{Harness, ok_extractor};
use tower::ServiceExt;

/// App state whose search index is down.
fn state(db: PgPool) -> anyhow::Result<AppState> {
    let harness = Harness::new(&db, ok_extractor(), MemoryIndex::failing())?;
    Ok(harness.state(&db, 1024))
}

async fn get(state: AppState, path: &str) -> anyhow::Result<(StatusCode, String)> {
    let response = router(state)
        .oneshot(Request::get(path).body(Body::empty())?)
        .await?;
    let status = response.status();
    let body = response.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8(body.to_vec())?))
}

#[sqlx::test]
async fn healthz_is_always_ok(db: PgPool) -> anyhow::Result<()> {
    let state = state(db)?;
    assert_eq!(
        get(state, "/healthz").await?,
        (StatusCode::OK, "ok".to_owned())
    );
    Ok(())
}

#[sqlx::test]
async fn readyz_reports_each_dependency(db: PgPool) -> anyhow::Result<()> {
    let state = state(db)?;
    let (status, body) = get(state, "/readyz").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "postgres": "ok", "meilisearch": "unavailable" })
    );
    Ok(())
}

#[sqlx::test]
async fn readyz_fails_when_postgres_is_gone(db: PgPool) -> anyhow::Result<()> {
    db.close().await;
    let state = state(db)?;
    let (status, body) = get(state, "/readyz").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains(r#""postgres":"unavailable""#), "{body}");
    Ok(())
}

#[sqlx::test]
async fn readyz_uses_the_real_meilisearch_client(db: PgPool) -> anyhow::Result<()> {
    // Nothing listens on the discard port, so Meilisearch looks down.
    let mut state = state(db)?;
    state.search = Arc::new(Meili::new("http://127.0.0.1:9", None).unwrap());
    let (status, body) = get(state, "/readyz").await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains(r#""meilisearch":"unavailable""#), "{body}");
    Ok(())
}

/// Serve `app` on an ephemeral loopback port and return its address.
async fn spawn(app: axum::Router) -> anyhow::Result<std::net::SocketAddr> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(addr)
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[sqlx::test]
async fn healthcheck_passes_against_a_running_server(db: PgPool) -> anyhow::Result<()> {
    let addr = spawn(router(state(db)?)).await?;
    healthcheck::probe(addr, PROBE_TIMEOUT).await.unwrap();
    Ok(())
}

#[tokio::test]
async fn healthcheck_fails_when_nothing_listens() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    assert!(healthcheck::probe(addr, PROBE_TIMEOUT).await.is_err());
}

#[tokio::test]
async fn healthcheck_fails_on_a_non_200_answer() -> anyhow::Result<()> {
    let app = axum::Router::new().route(
        "/healthz",
        axum::routing::get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
    );
    let addr = spawn(app).await?;
    let error = healthcheck::probe(addr, PROBE_TIMEOUT).await.unwrap_err();
    assert!(error.to_string().contains("503"), "{error}");
    Ok(())
}

#[tokio::test]
async fn healthcheck_gives_up_after_the_timeout() {
    // Accepts the connection but never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _hold = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await
    });
    let started = std::time::Instant::now();
    assert!(
        healthcheck::probe(addr, Duration::from_millis(200))
            .await
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn healthcheck_targets_loopback_when_bound_to_every_interface() {
    let target = |bind: &str| healthcheck::target(bind.parse().unwrap()).to_string();
    assert_eq!(target("0.0.0.0:8080"), "127.0.0.1:8080");
    assert_eq!(target("[::]:8080"), "[::1]:8080");
    assert_eq!(target("192.0.2.10:9000"), "192.0.2.10:9000");
}

/// Run `mission-control healthcheck` with only `BIND_ADDR` set (no
/// `DATABASE_URL`: the probe must not need the database).
async fn run_healthcheck(bind_addr: &str) -> anyhow::Result<std::process::Output> {
    Ok(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_mission-control"))
            .arg("healthcheck")
            .env_clear()
            .env("BIND_ADDR", bind_addr)
            .output()
            .await?,
    )
}

#[sqlx::test]
async fn healthcheck_command_exits_zero_for_a_healthy_server(db: PgPool) -> anyhow::Result<()> {
    let addr = spawn(router(state(db)?)).await?;
    let output = run_healthcheck(&format!("0.0.0.0:{}", addr.port())).await?;
    assert!(output.status.success(), "{output:?}");
    Ok(())
}

#[tokio::test]
async fn healthcheck_command_exits_non_zero_when_down() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let output = run_healthcheck(&addr.to_string()).await?;
    assert!(!output.status.success(), "{output:?}");
    Ok(())
}

//! HTTP server: routes, shared state and lifecycle.

pub mod auth;
mod documents;
pub mod error;
pub mod original;
pub mod upload_form;
pub mod v1;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use sqlx::PgPool;
use tokio::net::TcpListener;

use crate::ingest::Ingestor;
use crate::mcp::{self, McpSettings};
use crate::query::Sandbox;
use crate::search::SearchIndex;
use crate::ui::auth::BasicCredentials;
use error::ApiError;

/// Room for multipart boundaries and metadata fields on top of the file.
const MULTIPART_OVERHEAD: usize = 64 * 1024;

/// How long a readiness probe waits for each dependency.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    pub search: Arc<dyn SearchIndex>,
    pub ingestor: Arc<Ingestor>,
    /// Largest accepted file (`MAX_UPLOAD_BYTES`).
    pub max_upload_bytes: usize,
    /// Base URL for links handed to bots (`PUBLIC_BASE_URL`), no trailing slash.
    pub public_base_url: String,
    /// Limits and role for the `query` tool.
    pub sandbox: Sandbox,
    pub mcp: McpSettings,
    /// Basic-auth credentials for the web UI; `None` leaves it open.
    pub ui_basic_auth: Option<BasicCredentials>,
}

pub fn router(state: AppState) -> Router {
    let upload_limit = state.max_upload_bytes.saturating_add(MULTIPART_OVERHEAD);
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route(
            "/api/documents",
            post(documents::upload).layer(DefaultBodyLimit::max(upload_limit)),
        )
        .route(
            "/api/documents/{id}",
            get(documents::get).patch(documents::patch),
        )
        .route("/api/documents/{id}/original", get(documents::original))
        .nest("/api/v1", v1::routes(upload_limit))
        .route_service(
            "/mcp",
            tower::ServiceBuilder::new()
                .layer(middleware::from_fn_with_state(state.clone(), require_bot))
                .service(mcp::service(state.clone())),
        )
        .merge(crate::ui::routes(state.clone(), upload_limit))
        .with_state(state)
}

/// Serve until SIGINT/SIGTERM, then finish in-flight requests.
pub async fn serve(listener: TcpListener, state: AppState) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
}

/// Authenticate the bearer token (401 if missing or invalid) and hand the
/// [`Bot`](crate::tokens::Bot) to the MCP tools, which check scopes.
async fn require_bot(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let bot = auth::authenticate(&state.db, request.headers()).await?;
    request.extensions_mut().insert(bot);
    Ok(next.run(request).await)
}

/// Liveness: the process is up and serving requests.
async fn healthz() -> &'static str {
    "ok"
}

#[derive(Debug, Serialize)]
struct Readiness {
    postgres: &'static str,
    meilisearch: &'static str,
}

/// Readiness: Postgres and Meilisearch are reachable.
async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Readiness>) {
    let (postgres, meilisearch) = tokio::join!(
        probe(async { sqlx::query("SELECT 1").execute(&state.db).await.is_ok() }),
        probe(state.search.is_healthy()),
    );
    let status = if postgres && meilisearch {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let label = |ok: bool| if ok { "ok" } else { "unavailable" };
    (
        status,
        Json(Readiness {
            postgres: label(postgres),
            meilisearch: label(meilisearch),
        }),
    )
}

async fn probe(check: impl Future<Output = bool>) -> bool {
    tokio::time::timeout(PROBE_TIMEOUT, check)
        .await
        .unwrap_or(false)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!("cannot listen for Ctrl-C: {e}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                tracing::error!("cannot listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received");
}

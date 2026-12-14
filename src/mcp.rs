//! MCP server for bots: streamable HTTP at `/mcp`, stateless, JSON
//! responses.
//!
//! The HTTP layer in front of it authenticates the bearer token and puts
//! the [`Bot`] into the request extensions; rmcp hands the request parts to
//! each tool, which checks the scope it needs (`read` or `write`). Tool
//! failures come back as tool results with `isError: true` so the calling
//! model can see and correct them.

use std::sync::Arc;

use axum::http::request::Parts;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::Extension;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{Json, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::http::AppState;
use crate::records::{self, NewRecord, RecordsError, Upserted};
use crate::tokens::{Bot, Scope};

/// Settings for the `/mcp` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSettings {
    /// Accepted `Host` header values (rmcp's DNS-rebinding protection).
    pub allowed_hosts: Vec<String>,
    /// Largest accepted request body, in bytes.
    pub max_body_bytes: usize,
}

pub type McpService = StreamableHttpService<Tools, NeverSessionManager>;

/// The `/mcp` tower service.
pub fn service(state: AppState) -> McpService {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(state.mcp.allowed_hosts.clone())
        .with_max_request_body_bytes(state.mcp.max_body_bytes)
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None);
    let state = Arc::new(state);
    StreamableHttpService::new(
        move || Ok(Tools::new(state.clone())),
        Arc::new(NeverSessionManager::default()),
        config,
    )
}

#[derive(Clone)]
pub struct Tools {
    state: Arc<AppState>,
    tool_router: ToolRouter<Self>,
}

/// The authenticated bot, if its token has `scope`.
fn authorize(parts: &Parts, scope: Scope) -> Result<Bot, String> {
    let bot = parts
        .extensions
        .get::<Bot>()
        .cloned()
        .ok_or_else(|| "not authenticated".to_owned())?;
    if bot.has(scope) {
        Ok(bot)
    } else {
        Err(format!("this token lacks the {} scope", scope.as_str()))
    }
}

/// Log an unexpected failure and give the caller a generic message.
fn internal(e: impl std::fmt::Display) -> String {
    tracing::error!("MCP tool failed: {e}");
    "internal error".to_owned()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct Placeholder {}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddRecordsParams {
    /// Up to 1000 records. Each is upserted by (source, external_id).
    pub records: Vec<NewRecord>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AddRecordsResult {
    /// One entry per submitted record, in order.
    pub records: Vec<Upserted>,
}

#[tool_router]
impl Tools {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(description = "Full-text search across documents and records.")]
    async fn search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(_): Parameters<Placeholder>,
    ) -> Result<Json<serde_json::Value>, String> {
        authorize(&parts, Scope::Read)?;
        let _ = &self.state;
        Err("not implemented yet".into())
    }

    #[tool(description = "A document's Markdown text, tags, metadata and a link to its page.")]
    async fn get_document(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(_): Parameters<Placeholder>,
    ) -> Result<Json<serde_json::Value>, String> {
        authorize(&parts, Scope::Read)?;
        Err("not implemented yet".into())
    }

    #[tool(description = "Read-only SQL or a named preset query.")]
    async fn query(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(_): Parameters<Placeholder>,
    ) -> Result<Json<serde_json::Value>, String> {
        authorize(&parts, Scope::Read)?;
        Err("not implemented yet".into())
    }

    #[tool(
        description = "Add or update structured records (transactions, balances, bills, usage, \
                       orders, tax_room) in one all-or-nothing batch. A record is identified by \
                       (source, external_id): re-sending it is idempotent and reports \
                       `unchanged`; changed values update it in place. `source` defaults to \
                       this bot's name. Amounts are decimal strings, negative for money out. \
                       Requires the write scope."
    )]
    async fn add_records(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<AddRecordsParams>,
    ) -> Result<Json<AddRecordsResult>, String> {
        let bot = authorize(&parts, Scope::Write)?;
        let state = &self.state;
        match records::upsert(&state.db, state.search.as_ref(), &bot.name, params.records).await {
            Ok(records) => Ok(Json(AddRecordsResult { records })),
            Err(RecordsError::Invalid(message)) => Err(message),
            Err(e) => Err(internal(e)),
        }
    }

    #[tool(description = "Upload a document as base64 (requires the write scope).")]
    async fn upload_document(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(_): Parameters<Placeholder>,
    ) -> Result<Json<serde_json::Value>, String> {
        authorize(&parts, Scope::Write)?;
        Err("not implemented yet".into())
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "mission-control",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(
                "Search, read and add household documents and records. \
                 Tools that change data need a token with the write scope.",
            )
    }
}

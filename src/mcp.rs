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

use crate::description::{Description, MAX_DESCRIPTION_CHARS};
use crate::documents::{self, Document};
use crate::http::AppState;
use crate::ingest::{IngestError, Metadata, Upload};
use crate::query::{self, Preset, QueryError, QueryResult};
use crate::records::{self, NewRecord, RecordsError, Upserted};
use crate::search::{DocumentHit, RecordEntry, SearchRequest, Target};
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
#[serde(deny_unknown_fields)]
pub struct QueryParams {
    /// One read-only statement (SELECT, WITH, VALUES or TABLE).
    #[serde(default)]
    pub sql: Option<String>,
    /// A named query instead of `sql`.
    #[serde(default)]
    pub preset: Option<Preset>,
}

/// Most hits per index a search may ask for.
const MAX_SEARCH_LIMIT: usize = 100;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    /// Words to look for (typo-tolerant). Empty matches everything.
    #[serde(default)]
    pub query: String,
    /// documents, records or all (default).
    #[serde(default)]
    pub target: Target,
    /// Document type (e.g. "bill") or record kind (e.g. "transaction").
    #[serde(default, rename = "type")]
    pub r#type: Option<String>,
    /// Who supplied it (bot name, "inbox", "ui").
    #[serde(default)]
    pub source: Option<String>,
    /// Earliest document date / record date, YYYY-MM-DD.
    #[serde(default)]
    pub date_from: Option<chrono::NaiveDate>,
    /// Latest document date / record date, YYYY-MM-DD (inclusive).
    #[serde(default)]
    pub date_to: Option<chrono::NaiveDate>,
    /// Smallest amount (records: the amount; documents: any of their amounts).
    #[serde(default)]
    pub amount_min: Option<f64>,
    /// Largest amount.
    #[serde(default)]
    pub amount_max: Option<f64>,
    /// Hits per index, 1 to 100 (default 20).
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DocumentHitView {
    #[serde(flatten)]
    pub hit: DocumentHit,
    /// The document's page in the web UI.
    pub url: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SearchView {
    pub documents: Vec<DocumentHitView>,
    pub records: Vec<RecordEntry>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetDocumentParams {
    /// Document id (from search results or upload_document).
    pub id: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DocumentView {
    #[serde(flatten)]
    pub document: Document,
    /// The document's page in the web UI (original file next to its text).
    pub url: String,
    /// Records linked to this document.
    pub records: Vec<RecordEntry>,
}

/// Link to a document's page in the web UI.
fn document_url(state: &AppState, id: i64) -> String {
    format!("{}/documents/{id}", state.public_base_url)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UploadParams {
    /// Original file name, e.g. "statement-2026-01.pdf" (the extension
    /// helps detect CSV files).
    pub filename: String,
    /// The file's bytes, base64-encoded (standard alphabet, with padding).
    pub content_base64: String,
    /// Required: a short plain-text summary of what the file is about
    /// (1 to 2000 characters after trimming), e.g. "March power bill for
    /// the house, due April 15". Searchable and shown in the web UI.
    // `Option` so a missing value reaches `Description::required` and gets
    // the same error message as a blank one; the schema still says required.
    #[schemars(required, with = "String", length(min = 1, max = MAX_DESCRIPTION_CHARS))]
    pub description: Option<String>,
    /// Optional metadata: title, correspondent, doc_type, doc_date
    /// (YYYY-MM-DD), owner (person; created if new), amounts, tags.
    #[serde(default)]
    pub metadata: Metadata,
    /// Stored as the document's source; defaults to this bot's name.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct UploadResult {
    pub document_id: i64,
    /// True if these bytes were already stored: the existing document is
    /// returned and the new metadata ignored (a missing stored description
    /// is filled in from this upload).
    pub duplicate: bool,
    pub job_id: i64,
    /// succeeded, failed, unsupported or pending.
    pub extraction_status: String,
    pub extraction_error: Option<String>,
    /// The document's page in the web UI.
    pub url: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDescriptionParams {
    /// Document id (from search results or upload_document).
    pub document_id: i64,
    /// The new summary: plain text, 1 to 2000 characters after trimming.
    /// Replaces the current description.
    // `Option` for the same reason as in `UploadParams`.
    #[schemars(required, with = "String", length(min = 1, max = MAX_DESCRIPTION_CHARS))]
    pub description: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SetDescriptionResult {
    pub document_id: i64,
    /// The description as stored (trimmed).
    pub description: String,
    /// The document's page in the web UI.
    pub url: String,
}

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

    #[tool(
        description = "Full-text search across documents and records, with optional filters \
                       by type (document type or record kind), source, date range and amount \
                       range. Returns document hits (metadata, a text snippet, page URL; use \
                       get_document for the full text) and record hits. Requires the read scope."
    )]
    async fn search(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<Json<SearchView>, String> {
        authorize(&parts, Scope::Read)?;
        let state = &self.state;
        let request = SearchRequest {
            query: params.query,
            target: params.target,
            r#type: params.r#type,
            source: params.source,
            correspondent: None,
            owner: None,
            date_from: params.date_from,
            date_to: params.date_to,
            amount_min: params.amount_min,
            amount_max: params.amount_max,
            limit: params
                .limit
                .unwrap_or(SearchRequest::DEFAULT_LIMIT)
                .clamp(1, MAX_SEARCH_LIMIT),
        };
        let results = state.search.search(&request).await.map_err(internal)?;
        Ok(Json(SearchView {
            documents: results
                .documents
                .into_iter()
                .map(|hit| DocumentHitView {
                    url: document_url(state, hit.id),
                    hit,
                })
                .collect(),
            records: results.records,
        }))
    }

    #[tool(
        description = "Get one document: its extracted Markdown text, tags, metadata \
                       (correspondent, type, date, owner, amounts), linked records and the URL \
                       of its page, which shows the original file. Requires the read scope."
    )]
    async fn get_document(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<GetDocumentParams>,
    ) -> Result<Json<DocumentView>, String> {
        authorize(&parts, Scope::Read)?;
        let state = &self.state;
        let document = documents::get(&state.db, params.id)
            .await
            .map_err(internal)?
            .ok_or_else(|| format!("document {} not found", params.id))?;
        let records = records::for_document(&state.db, document.id)
            .await
            .map_err(internal)?;
        Ok(Json(DocumentView {
            url: document_url(state, document.id),
            document,
            records,
        }))
    }

    #[tool(
        description = "Query Postgres read-only. Give either `sql` (one SELECT/WITH/VALUES/TABLE \
                       statement; runs in a read-only transaction with a timeout and a row \
                       cap) or `preset` (spending_by_counterparty {from, to}, monthly_totals \
                       {kind, from, to}, latest_balances {as_of}). Tables: documents, records, \
                       accounts, people. Rows come back as JSON objects; cast numerics to text \
                       (amount::text) for exact decimals. Requires the read scope."
    )]
    async fn query(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<QueryParams>,
    ) -> Result<Json<QueryResult>, String> {
        authorize(&parts, Scope::Read)?;
        let state = &self.state;
        let result = match (params.sql, params.preset) {
            (Some(sql), None) => query::run(&state.db, &sql, &state.sandbox).await,
            (None, Some(preset)) => query::preset(&state.db, &preset, &state.sandbox).await,
            _ => return Err("give exactly one of sql or preset".into()),
        };
        match result {
            Ok(result) => Ok(Json(result)),
            Err(QueryError::Rejected(message)) => Err(message),
            Err(e) => Err(internal(e)),
        }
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

    #[tool(
        description = "Upload a document (PDF, office file, CSV or image) as base64 with a \
                       required description (a short plain-text summary of what the file is \
                       about, at most 2000 characters) and optional metadata. Text is extracted locally (OCR for scans) before \
                       this returns. Identical bytes are stored once: a re-upload returns the \
                       existing document with duplicate=true. Requires the write scope."
    )]
    async fn upload_document(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<UploadParams>,
    ) -> Result<Json<UploadResult>, String> {
        use base64::Engine;

        let bot = authorize(&parts, Scope::Write)?;
        let description =
            Description::required(params.description.as_deref()).map_err(|e| e.to_string())?;
        let state = &self.state;
        let max = state.max_upload_bytes;
        let encoded = params.content_base64.trim();
        if encoded.len() / 4 * 3 > max + 3 {
            return Err(format!("the file is larger than {max} bytes"));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| format!("content_base64 is not valid base64: {e}"))?;
        if bytes.len() > max {
            return Err(format!("the file is larger than {max} bytes"));
        }
        let source = params
            .source
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| bot.name.clone());
        let mut extra = serde_json::Map::new();
        extra.insert("uploaded_by".into(), bot.name.into());

        let ingested = state
            .ingestor
            .ingest(Upload {
                filename: params.filename,
                bytes,
                description: Some(description),
                metadata: params.metadata,
                source,
                extra,
            })
            .await
            .map_err(|e| match e {
                IngestError::Invalid(message) => message,
                other => internal(other),
            })?;
        let document = documents::get(&state.db, ingested.document_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| internal("ingested document vanished"))?;
        Ok(Json(UploadResult {
            document_id: document.id,
            duplicate: ingested.duplicate,
            job_id: ingested.job_id,
            extraction_status: document.extraction_status,
            extraction_error: document.extraction_error,
            url: document_url(state, document.id),
        }))
    }

    #[tool(
        description = "Set or replace the description of an existing document: a short \
                       plain-text summary of what the file is about (1 to 2000 characters). \
                       Use it for documents that have none (description null) or to correct \
                       one. The document is re-indexed for search. Requires the write scope."
    )]
    async fn set_description(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(params): Parameters<SetDescriptionParams>,
    ) -> Result<Json<SetDescriptionResult>, String> {
        authorize(&parts, Scope::Write)?;
        let description =
            Description::required(params.description.as_deref()).map_err(|e| e.to_string())?;
        let state = &self.state;
        let id = params.document_id;
        let found = documents::set_description(&state.db, state.search.as_ref(), id, &description)
            .await
            .map_err(internal)?;
        if !found {
            return Err(format!("document {id} not found"));
        }
        Ok(Json(SetDescriptionResult {
            document_id: id,
            description: description.to_string(),
            url: document_url(state, id),
        }))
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

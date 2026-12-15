//! Operations shared by the bot interfaces: the MCP tools (`crate::mcp`)
//! and the REST API under `/api/v1` (`crate::http::v1`). Both are thin
//! adapters over these functions, so they return the same data.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::documents::{self, Document};
use crate::http::AppState;
use crate::records;
use crate::search::{DocumentHit, RecordEntry, SearchError, SearchRequest, Target};

/// A document with its linked records and its page in the web UI.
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
pub fn document_url(state: &AppState, id: i64) -> String {
    format!("{}/documents/{id}", state.public_base_url)
}

/// One document with its records; `None` if there is no document `id`.
pub async fn get_document(state: &AppState, id: i64) -> Result<Option<DocumentView>, sqlx::Error> {
    let Some(document) = documents::get(&state.db, id).await? else {
        return Ok(None);
    };
    let records = records::for_document(&state.db, document.id).await?;
    Ok(Some(DocumentView {
        url: document_url(state, document.id),
        document,
        records,
    }))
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

/// Run a search; document hits get their page URL.
pub async fn search(state: &AppState, params: SearchParams) -> Result<SearchView, SearchError> {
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
    let results = state.search.search(&request).await?;
    Ok(SearchView {
        documents: results
            .documents
            .into_iter()
            .map(|hit| DocumentHitView {
                url: document_url(state, hit.id),
                hit,
            })
            .collect(),
        records: results.records,
    })
}

//! The browsing web UI: server-rendered askama pages, with htmx for
//! partial updates. Meant for a private network (see the README).

mod markdown;

use askama::Template;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;

use crate::documents::{self, Document};
use crate::http::AppState;
use crate::http::original::{self, Disposition};
use crate::records;
use crate::search::RecordEntry;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/documents/{id}", get(document_page))
        .route("/documents/{id}/file", get(document_file))
}

/// An error page with a status.
#[derive(Debug)]
pub enum UiError {
    NotFound,
    Internal(String),
}

impl IntoResponse for UiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            UiError::NotFound => (StatusCode::NOT_FOUND, "Not found.".to_owned()),
            UiError::Internal(detail) => {
                tracing::error!("UI request failed: {detail}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Something went wrong.".to_owned(),
                )
            }
        };
        (status, message).into_response()
    }
}

impl From<sqlx::Error> for UiError {
    fn from(e: sqlx::Error) -> Self {
        UiError::Internal(format!("database: {e}"))
    }
}

fn render(template: &impl Template) -> Result<Html<String>, UiError> {
    template
        .render()
        .map(Html)
        .map_err(|e| UiError::Internal(format!("template: {e}")))
}

/// How the document page shows the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Viewer {
    Pdf,
    Image,
    /// Anything the browser should not render itself: a download link.
    Download,
}

impl Viewer {
    fn for_mime(mime: &str) -> Self {
        match mime {
            "application/pdf" => Viewer::Pdf,
            "image/png" | "image/jpeg" => Viewer::Image,
            _ => Viewer::Download,
        }
    }
}

/// A document prepared for display.
struct DocumentView {
    id: i64,
    viewer: Viewer,
    heading: String,
    original_filename: String,
    correspondent: Option<String>,
    doc_type: Option<String>,
    doc_date: Option<String>,
    owner: Option<String>,
    /// `"42.50 CAD"`, prefixed with the label if any.
    amounts: Vec<String>,
    tags: Vec<String>,
    markdown_html: Option<String>,
}

impl From<Document> for DocumentView {
    fn from(d: Document) -> Self {
        let amounts = d
            .amounts
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let field = |key| a.get(key).and_then(|v| v.as_str()).unwrap_or_default();
                match a.get("label").and_then(|v| v.as_str()) {
                    Some(label) => format!("{label}: {} {}", field("amount"), field("currency")),
                    None => format!("{} {}", field("amount"), field("currency")),
                }
            })
            .collect();
        Self {
            id: d.id,
            viewer: Viewer::for_mime(&d.mime),
            heading: d
                .title
                .clone()
                .unwrap_or_else(|| d.original_filename.clone()),
            original_filename: d.original_filename,
            correspondent: d.correspondent,
            doc_type: d.doc_type,
            doc_date: d.doc_date.map(|date| date.to_string()),
            owner: d.owner,
            amounts,
            tags: d.tags,
            markdown_html: d.markdown.as_deref().map(markdown::to_html),
        }
    }
}

/// A record linked to the document, prepared for display.
struct RecordRow {
    occurred_on: String,
    kind: String,
    amount: Option<String>,
    counterparty: Option<String>,
    description: Option<String>,
    account: Option<String>,
    source: String,
}

impl From<RecordEntry> for RecordRow {
    fn from(r: RecordEntry) -> Self {
        Self {
            occurred_on: r.occurred_on,
            kind: r.kind,
            amount: r.amount.map(|amount| {
                format!(
                    "{} {}",
                    money(amount),
                    r.currency.as_deref().unwrap_or_default()
                )
            }),
            counterparty: r.counterparty,
            description: r.description,
            account: r.account,
            source: r.source,
        }
    }
}

/// At least two decimals, up to the four Postgres stores: `-12.50`, `0.1234`.
fn money(amount: f64) -> String {
    let full = format!("{amount:.4}");
    let trimmed = full.trim_end_matches('0');
    match trimmed.split_once('.') {
        Some((_, fraction)) if fraction.len() < 2 => format!("{amount:.2}"),
        _ => trimmed.to_owned(),
    }
}

#[derive(Template)]
#[template(path = "document.html")]
struct DocumentPage {
    doc: DocumentView,
    records: Vec<RecordRow>,
}

/// `GET /documents/{id}`
async fn document_page(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Html<String>, UiError> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or(UiError::NotFound)?;
    let records = records::for_document(&state.db, id).await?;
    render(&DocumentPage {
        doc: document.into(),
        records: records.into_iter().map(RecordRow::from).collect(),
    })
}

/// `GET /documents/{id}/file`: the original for the page's viewer. Only
/// PDFs and PNG/JPEG images are served inline with their type; anything
/// else is a download as `application/octet-stream`, so no stored file can
/// ever be rendered as HTML, SVG or script on this origin.
async fn document_file(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Response, UiError> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or(UiError::NotFound)?;
    let (content_type, disposition) = match Viewer::for_mime(&document.mime) {
        Viewer::Pdf | Viewer::Image => (document.mime.as_str(), Disposition::Inline),
        Viewer::Download => ("application/octet-stream", Disposition::Attachment),
    };
    original::respond(state.ingestor.store(), &document, content_type, disposition)
        .await
        .map_err(UiError::Internal)
}

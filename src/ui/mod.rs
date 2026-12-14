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

pub fn routes() -> Router<AppState> {
    Router::new().route("/documents/{id}", get(document_page))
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

/// A document prepared for display.
struct DocumentView {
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

#[derive(Template)]
#[template(path = "document.html")]
struct DocumentPage {
    doc: DocumentView,
}

/// `GET /documents/{id}`
async fn document_page(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Html<String>, UiError> {
    let document = documents::get(&state.db, id)
        .await?
        .ok_or(UiError::NotFound)?;
    render(&DocumentPage {
        doc: document.into(),
    })
}

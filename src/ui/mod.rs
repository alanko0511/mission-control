//! The browsing web UI: server-rendered askama pages, with htmx for
//! partial updates. Meant for a private network (see the README).

pub mod auth;
mod markdown;

use askama::Template;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use chrono::NaiveDate;
use serde::Deserialize;
use sqlx::PgPool;

use crate::documents::{self, Document, ListFilter};
use crate::http::AppState;
use crate::http::original::{self, Disposition};
use crate::http::upload_form::{self, Fields, UploadForm};
use crate::ingest::{IngestError, Upload};
use crate::records;
use crate::search::{DocumentHit, RecordEntry, SearchRequest, Target};

/// The UI routes, behind basic auth if configured in `state`.
/// `upload_limit` caps the `/upload` request body.
pub fn routes(state: AppState, upload_limit: usize) -> Router<AppState> {
    Router::new()
        .route("/", get(search_page))
        .route("/documents", get(list_page))
        .route("/static/{name}", get(asset))
        .route("/documents/{id}", get(document_page))
        .route("/documents/{id}/file", get(document_file))
        .route(
            "/upload",
            get(upload_page)
                .post(upload)
                .layer(DefaultBodyLimit::max(upload_limit)),
        )
        .layer(middleware::from_fn_with_state(state, require_basic_auth))
        .layer(middleware::map_response(security_headers))
}

/// With `UI_BASIC_AUTH_*` set, a request without the right credentials
/// gets 401 and a challenge, before any handler runs.
async fn require_basic_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    match &state.ui_basic_auth {
        Some(credentials) if !credentials.accepts(request.headers().get(header::AUTHORIZATION)) => {
            (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    r#"Basic realm="mission-control", charset="UTF-8""#,
                )],
                "Authentication required.",
            )
                .into_response()
        }
        _ => next.run(request).await,
    }
}

/// Pages load scripts, styles, images and frames from this origin only:
/// no inline script or style, no plugins, no eval (htmx runs with
/// `allowEval: false`).
const PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self'; frame-src 'self'; connect-src 'self'; form-action 'self'; \
    base-uri 'none'; frame-ancestors 'self'";

/// Originals are only served inline as PDF, PNG or JPEG (never HTML or
/// SVG), so their policy only limits who may frame them. A stricter one
/// could stop browsers' built-in PDF viewers from working.
const FILE_CSP: &str = "frame-ancestors 'self'";

/// Headers on every UI response; a handler may set its own CSP first.
async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, PAGE_CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // Same-origin framing is allowed for the document viewer.
        (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// An error page with a status.
#[derive(Debug)]
pub enum UiError {
    BadRequest(String),
    NotFound,
    Internal(String),
}

impl IntoResponse for UiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            UiError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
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
    source: Option<String>,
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
            source: d.source,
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
    let mut response =
        original::respond(state.ingestor.store(), &document, content_type, disposition)
            .await
            .map_err(UiError::Internal)?;
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(FILE_CSP),
    );
    Ok(response)
}

/// Search and list filters as typed in the form (blank means unset).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Filters {
    q: String,
    doc_type: String,
    correspondent: String,
    owner: String,
    date_from: String,
    date_to: String,
}

impl Filters {
    fn text(value: &str) -> Option<String> {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    }

    fn date(name: &str, value: &str) -> Result<Option<NaiveDate>, UiError> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(None);
        }
        NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| UiError::BadRequest(format!("{name} must be a date like 2026-03-31")))
    }

    fn list_filter(&self) -> Result<ListFilter, UiError> {
        Ok(ListFilter {
            doc_type: Self::text(&self.doc_type),
            correspondent: Self::text(&self.correspondent),
            owner: Self::text(&self.owner),
            date_from: Self::date("date_from", &self.date_from)?,
            date_to: Self::date("date_to", &self.date_to)?,
        })
    }

    /// `?doc_type=bill&page=2`: the set filters plus `page`, for pager links.
    fn link(&self, page: i64) -> String {
        let mut pairs: Vec<(&str, String)> = [
            ("q", &self.q),
            ("doc_type", &self.doc_type),
            ("correspondent", &self.correspondent),
            ("owner", &self.owner),
            ("date_from", &self.date_from),
            ("date_to", &self.date_to),
        ]
        .into_iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .map(|(key, value)| (key, value.trim().to_owned()))
        .collect();
        pairs.push(("page", page.to_string()));
        format!(
            "?{}",
            serde_urlencoded::to_string(pairs).unwrap_or_default()
        )
    }

    fn search_request(&self) -> Result<SearchRequest, UiError> {
        Ok(SearchRequest {
            target: Target::Documents,
            r#type: Self::text(&self.doc_type),
            correspondent: Self::text(&self.correspondent),
            owner: Self::text(&self.owner),
            date_from: Self::date("date_from", &self.date_from)?,
            date_to: Self::date("date_to", &self.date_to)?,
            limit: SEARCH_LIMIT,
            ..SearchRequest::new(self.q.trim())
        })
    }
}

/// Hits shown on the search page.
const SEARCH_LIMIT: usize = 50;

/// Known values offered as suggestions in the filter inputs.
#[derive(Debug, Default, sqlx::FromRow)]
struct Facets {
    doc_types: Vec<String>,
    correspondents: Vec<String>,
    owners: Vec<String>,
}

impl Facets {
    async fn load(db: &PgPool) -> Result<Self, sqlx::Error> {
        sqlx::query_as(
            "SELECT
                 ARRAY(SELECT DISTINCT doc_type FROM documents
                       WHERE doc_type IS NOT NULL ORDER BY 1) AS doc_types,
                 ARRAY(SELECT DISTINCT correspondent FROM documents
                       WHERE correspondent IS NOT NULL ORDER BY 1) AS correspondents,
                 ARRAY(SELECT name FROM people ORDER BY 1) AS owners",
        )
        .fetch_one(db)
        .await
    }
}

/// True for an htmx request that swaps part of the page. History restores
/// (`HX-History-Restore-Request`) need the full page.
fn is_partial(headers: &HeaderMap) -> bool {
    headers.get("HX-Request").is_some_and(|v| v == "true")
        && !headers.contains_key("HX-History-Restore-Request")
}

/// Mark a response that depends on `HX-Request` (page or fragment) so
/// caches keep the two apart.
fn varies_on_htmx(html: Html<String>) -> Response {
    let mut response = html.into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("HX-Request"));
    response
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchPage {
    filters: Filters,
    facets: Facets,
    hits: Vec<DocumentHit>,
    unavailable: bool,
}

#[derive(Template)]
#[template(path = "_search_results.html")]
struct SearchResultsFragment {
    hits: Vec<DocumentHit>,
    unavailable: bool,
}

/// `GET /`: full-text search over documents with filters. If the search
/// index is down the page says so (503) and points to the document list,
/// which reads Postgres.
async fn search_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(filters): Query<Filters>,
) -> Result<Response, UiError> {
    let request = filters.search_request()?;
    let (hits, unavailable) = match state.search.search(&request).await {
        Ok(results) => (results.documents, false),
        Err(e) => {
            tracing::warn!("UI search failed: {e}");
            (Vec::new(), true)
        }
    };
    let html = if is_partial(&headers) {
        render(&SearchResultsFragment { hits, unavailable })?
    } else {
        let facets = Facets::load(&state.db).await?;
        render(&SearchPage {
            filters,
            facets,
            hits,
            unavailable,
        })?
    };
    let status = if unavailable {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    Ok((status, varies_on_htmx(html)).into_response())
}

/// Documents per list page.
const PAGE_SIZE: i64 = 25;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ListQuery {
    #[serde(flatten)]
    filters: Filters,
    page: Option<String>,
}

/// Links to the neighbouring list pages, if they exist.
struct Pager {
    previous: Option<String>,
    next: Option<String>,
}

#[derive(Template)]
#[template(path = "documents.html")]
struct ListPage {
    filters: Filters,
    facets: Facets,
    hits: Vec<DocumentHit>,
    pager: Pager,
}

#[derive(Template)]
#[template(path = "_list.html")]
struct ListFragment {
    hits: Vec<DocumentHit>,
    pager: Pager,
}

/// `GET /documents`: all documents, filtered and paginated.
async fn list_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Response, UiError> {
    let page = match query.page.as_deref().map(str::trim) {
        None | Some("") => 1,
        Some(raw) => raw
            .parse::<i64>()
            .ok()
            .filter(|page| (1..=1_000_000).contains(page))
            .ok_or_else(|| UiError::BadRequest("page must be a positive number".into()))?,
    };
    let filters = query.filters;
    let mut hits = documents::list(
        &state.db,
        &filters.list_filter()?,
        PAGE_SIZE + 1,
        (page - 1) * PAGE_SIZE,
    )
    .await?;
    let has_next = hits.len() > PAGE_SIZE as usize;
    hits.truncate(PAGE_SIZE as usize);
    let pager = Pager {
        previous: (page > 1).then(|| filters.link(page - 1)),
        next: has_next.then(|| filters.link(page + 1)),
    };
    let html = if is_partial(&headers) {
        render(&ListFragment { hits, pager })?
    } else {
        let facets = Facets::load(&state.db).await?;
        render(&ListPage {
            filters,
            facets,
            hits,
            pager,
        })?
    };
    Ok(varies_on_htmx(html))
}

/// What happened to an upload, shown under the form.
enum UploadOutcome {
    Stored { id: i64, name: String },
    Duplicate { id: i64, name: String },
    Failed(String),
}

#[derive(Template)]
#[template(path = "upload.html")]
struct UploadPage {
    facets: Facets,
    outcome: Option<UploadOutcome>,
}

#[derive(Template)]
#[template(path = "_upload_result.html")]
struct UploadResult {
    outcome: Option<UploadOutcome>,
}

/// `GET /upload`
async fn upload_page(State(state): State<AppState>) -> Result<Html<String>, UiError> {
    render(&UploadPage {
        facets: Facets::load(&state.db).await?,
        outcome: None,
    })
}

/// `POST /upload`: ingest a file from the form (source `ui`). The result
/// (or the reason it failed) is shown under the form, or returned alone
/// to htmx.
async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: Multipart,
) -> Result<Response, UiError> {
    let result = match same_origin(&headers) {
        Ok(()) => ingest_form(&state, form).await,
        Err(refused) => Err(refused),
    };
    let (status, outcome) = match result {
        Ok(outcome) => outcome,
        Err((status, message)) => (status, UploadOutcome::Failed(message)),
    };
    let html = if is_partial(&headers) {
        render(&UploadResult {
            outcome: Some(outcome),
        })?
    } else {
        render(&UploadPage {
            facets: Facets::load(&state.db).await?,
            outcome: Some(outcome),
        })?
    };
    Ok((status, varies_on_htmx(html)).into_response())
}

/// CSRF guard for state-changing requests. Browsers send `Origin` (and
/// `Sec-Fetch-Site`) with a POST; a request from another site, or one whose
/// origin cannot be compared with `Host`, is refused. Requests with
/// neither header do not come from a browser page and pass.
fn same_origin(headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let refused = || {
        Err((
            StatusCode::FORBIDDEN,
            "cross-site upload refused (the request did not come from this site)".to_owned(),
        ))
    };
    let header = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    if header("sec-fetch-site").is_some_and(|site| site == "cross-site" || site == "same-site") {
        return refused();
    }
    let Some(origin) = header("origin") else {
        return Ok(());
    };
    let authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    match (authority, header("host")) {
        (Some(authority), Some(host)) if authority.eq_ignore_ascii_case(host) => Ok(()),
        _ => refused(),
    }
}

async fn ingest_form(
    state: &AppState,
    form: Multipart,
) -> Result<(StatusCode, UploadOutcome), (StatusCode, String)> {
    let UploadForm {
        filename,
        bytes,
        metadata,
        ..
    } = upload_form::read(form, state.max_upload_bytes, Fields::Metadata)
        .await
        .map_err(|e| (e.status, e.message))?;
    let ingested = state
        .ingestor
        .ingest(Upload {
            filename,
            bytes,
            metadata,
            source: "ui".into(),
            extra: serde_json::Map::new(),
        })
        .await
        .map_err(|e| match e {
            IngestError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            other => {
                tracing::error!("UI upload failed: {other}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "the file could not be stored".to_owned(),
                )
            }
        })?;
    let id = ingested.document_id;
    let name = match documents::get(&state.db, id).await {
        Ok(Some(d)) => d.title.unwrap_or(d.original_filename),
        _ => format!("document {id}"),
    };
    Ok(if ingested.duplicate {
        (StatusCode::OK, UploadOutcome::Duplicate { id, name })
    } else {
        (StatusCode::CREATED, UploadOutcome::Stored { id, name })
    })
}

/// Vendored htmx (BSD Zero Clause License); see `static/README.md`.
const HTMX: &str = include_str!("../../static/htmx-2.0.4.min.js");
const CSS: &str = include_str!("../../static/app.css");

/// `GET /static/{name}`: assets embedded in the binary.
async fn asset(Path(name): Path<String>) -> Response {
    let (content_type, body) = match name.as_str() {
        "htmx-2.0.4.min.js" => ("text/javascript; charset=utf-8", HTMX),
        "app.css" => ("text/css; charset=utf-8", CSS),
        _ => return UiError::NotFound.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

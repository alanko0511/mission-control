//! The browsing web UI through the router (tower `oneshot`), against
//! Postgres with a fake extractor and the in-memory search index.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use chrono::NaiveDate;
use std::sync::Arc;

use common::Harness;
use http_body_util::BodyExt;
use mission_control::extract::{ExtractError, Extracted, Extractor, FileKind, Method};
use mission_control::http::{AppState, router};
use mission_control::ingest::{Amount, Metadata, Upload};
use mission_control::search::MemoryIndex;
use sqlx::PgPool;
use tower::ServiceExt;

const MAX_UPLOAD: usize = 4096;

struct Ui {
    db: PgPool,
    harness: Harness,
}

struct Page {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

/// Extracts every file to the same Markdown.
struct MarkdownExtractor(&'static str);

impl Extractor for MarkdownExtractor {
    fn extract(&self, _: &[u8], _: FileKind) -> Result<Extracted, ExtractError> {
        Ok(Extracted {
            markdown: self.0.into(),
            method: Method::Anydoc,
        })
    }
}

impl Ui {
    fn new(db: PgPool) -> Self {
        let harness = Harness::basic(&db);
        Self { db, harness }
    }

    fn extracting(db: PgPool, markdown: &'static str) -> Self {
        let extractor = Arc::new(MarkdownExtractor(markdown));
        let harness = Harness::new(&db, extractor, MemoryIndex::default());
        Self { db, harness }
    }

    fn state(&self) -> AppState {
        self.harness.state(&self.db, MAX_UPLOAD)
    }

    async fn send(&self, request: Request<Body>) -> Page {
        let response = router(self.state()).oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        Page {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    async fn get(&self, path: &str) -> Page {
        self.send(Request::get(path).body(Body::empty()).unwrap())
            .await
    }

    /// Ingest `bytes` as `filename` with `metadata`; returns the document id.
    async fn add(&self, filename: &str, bytes: &[u8], metadata: Metadata) -> i64 {
        self.harness
            .ingestor
            .ingest(Upload {
                filename: filename.into(),
                bytes: bytes.to_vec(),
                metadata,
                source: "test-bot".into(),
                extra: serde_json::Map::new(),
            })
            .await
            .unwrap()
            .document_id
    }
}

/// Decode the entities an HTML escaper produces.
fn unescape(html: &str) -> String {
    [
        ("&#60;", "<"),
        ("&lt;", "<"),
        ("&#62;", ">"),
        ("&gt;", ">"),
        ("&#34;", "\""),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&#x27;", "'"),
        ("&amp;", "&"),
        ("&#38;", "&"),
    ]
    .iter()
    .fold(html.to_owned(), |text, (entity, raw)| {
        text.replace(entity, raw)
    })
}

fn bill() -> Metadata {
    Metadata {
        title: Some("Hydro bill March".into()),
        correspondent: Some("Example Utility".into()),
        doc_type: Some("bill".into()),
        doc_date: NaiveDate::from_ymd_opt(2026, 3, 31),
        owner: Some("Sam Example".into()),
        amounts: vec![Amount {
            label: Some("total".into()),
            amount: "42.50".into(),
            currency: "CAD".into(),
        }],
        tags: vec!["utilities".into(), "2026".into()],
    }
}

#[sqlx::test]
async fn document_page_shows_metadata_and_extracted_text(db: PgPool) {
    let ui = Ui::new(db);
    let id = ui.add("hydro.pdf", b"%PDF-1.4 hydro", bill()).await;

    let page = ui.get(&format!("/documents/{id}")).await;

    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html"),
    );
    for expected in [
        "Hydro bill March",
        "hydro.pdf",
        "Example Utility",
        "bill",
        "2026-03-31",
        "Sam Example",
        "42.50 CAD",
        "utilities",
        // The fake extractor's Markdown.
        "extracted 14 bytes",
    ] {
        assert!(
            page.body.contains(expected),
            "{expected:?} missing:\n{}",
            page.body
        );
    }
}

#[sqlx::test]
async fn document_page_escapes_html_in_markdown_and_metadata(db: PgPool) {
    let markdown = "# Statement\n\n\
        <script>alert('md')</script>\n\n\
        Inline <img src=\"x\" onerror=\"alert('img')\"> html.\n\n\
        [click](javascript:alert('link')) and [site](https://example.com/a)\n\n\
        ![tracker](https://tracker.example.com/pixel.png)\n\n\
        <div hx-get=\"/upload\" hx-trigger=\"load\">htmx</div>\n";
    let ui = Ui::extracting(db, markdown);
    let metadata = Metadata {
        title: Some("<script>alert('title')</script>".into()),
        correspondent: Some("\"><img src=x onerror=alert('meta')>".into()),
        tags: vec!["<b>tag</b>".into()],
        ..Metadata::default()
    };
    let id = ui
        .add("<svg onload=alert(1)>.pdf", b"%PDF-1.4 xss", metadata)
        .await;

    let page = ui.get(&format!("/documents/{id}")).await;

    assert_eq!(page.status, StatusCode::OK);
    for injected in [
        "<script>alert",
        "<img src",
        "<svg",
        "<b>tag",
        "javascript:",
        "tracker.example.com",
        "<div hx-get",
    ] {
        assert!(
            !page.body.contains(injected),
            "{injected:?} reached the page:\n{}",
            page.body
        );
    }
    // Shown as text instead.
    let text = unescape(&page.body);
    for shown in [
        "<script>alert('title')</script>",
        "<script>alert('md')</script>",
        "\"><img src=x onerror=alert('meta')>",
        "<b>tag</b>",
        "<svg onload=alert(1)>.pdf",
    ] {
        assert!(text.contains(shown), "{shown:?} not shown as text");
    }
    assert!(
        page.body.contains("<h1>Statement</h1>"),
        "Markdown is rendered"
    );
    assert!(
        page.body
            .contains(r#"<a href="https://example.com/a">site</a>"#)
    );
}

impl Page {
    fn header(&self, name: header::HeaderName) -> &str {
        self.headers
            .get(&name)
            .unwrap_or_else(|| panic!("no {name} header"))
            .to_str()
            .unwrap()
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR fake image";

#[sqlx::test]
async fn pdfs_and_images_are_shown_inline_from_the_file_route(db: PgPool) {
    let ui = Ui::new(db);
    let pdf = ui.add("bill.pdf", b"%PDF-1.4 bill", bill()).await;
    let png = ui.add("receipt.png", PNG, Metadata::default()).await;

    let page = ui.get(&format!("/documents/{pdf}")).await;
    assert!(
        page.body
            .contains(&format!(r#"<iframe src="/documents/{pdf}/file""#)),
        "{}",
        page.body
    );
    let file = ui.get(&format!("/documents/{pdf}/file")).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.body, "%PDF-1.4 bill");
    assert_eq!(file.header(header::CONTENT_TYPE), "application/pdf");
    assert_eq!(file.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    assert!(
        file.header(header::CONTENT_DISPOSITION)
            .starts_with("inline; filename=\"bill.pdf\"")
    );

    let page = ui.get(&format!("/documents/{png}")).await;
    assert!(
        page.body
            .contains(&format!(r#"<img src="/documents/{png}/file""#))
    );
    let file = ui.get(&format!("/documents/{png}/file")).await;
    assert_eq!(file.header(header::CONTENT_TYPE), "image/png");
}

#[sqlx::test]
async fn other_files_are_offered_as_downloads_only(db: PgPool) {
    let ui = Ui::new(db);
    let csv = ui
        .add(
            "export.csv",
            b"date,amount\n2026-01-01,5\n",
            Metadata::default(),
        )
        .await;

    let page = ui.get(&format!("/documents/{csv}")).await;
    assert!(!page.body.contains("<iframe"));
    assert!(
        page.body
            .contains(&format!(r#"href="/documents/{csv}/file""#))
    );

    let file = ui.get(&format!("/documents/{csv}/file")).await;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(
        file.header(header::CONTENT_TYPE),
        "application/octet-stream"
    );
    assert_eq!(file.header(header::X_CONTENT_TYPE_OPTIONS), "nosniff");
    assert!(
        file.header(header::CONTENT_DISPOSITION)
            .starts_with("attachment; filename=\"export.csv\"")
    );
}

#[sqlx::test]
async fn unknown_documents_are_404(db: PgPool) {
    let ui = Ui::new(db);
    assert_eq!(ui.get("/documents/999").await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        ui.get("/documents/999/file").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ui.get("/documents/abc").await.status,
        StatusCode::BAD_REQUEST
    );
}

#[sqlx::test]
async fn document_page_lists_linked_records(db: PgPool) {
    let ui = Ui::new(db.clone());
    let id = ui.add("statement.pdf", b"%PDF-1.4 statement", bill()).await;
    let records: Vec<mission_control::records::NewRecord> =
        serde_json::from_value(serde_json::json!([
            {"kind": "transaction", "external_id": "t-1", "occurred_on": "2026-03-02",
             "amount": "-12.50", "currency": "CAD", "counterparty": "Example Grocer <b>",
             "description": "weekly shop", "document_id": id},
            {"kind": "usage", "external_id": "u-1", "occurred_on": "2026-03-31",
             "amount": "0.1234", "currency": "CAD", "document_id": id},
            {"kind": "transaction", "external_id": "other", "occurred_on": "2026-03-03",
             "counterparty": "Unlinked Shop"}
        ]))
        .unwrap();
    mission_control::records::upsert(&db, ui.harness.index.as_ref(), "bank-bot", records)
        .await
        .unwrap();

    let page = ui.get(&format!("/documents/{id}")).await;

    let text = unescape(&page.body);
    for expected in [
        "2026-03-02",
        "transaction",
        "-12.50 CAD",
        "Example Grocer <b>",
        "weekly shop",
        "usage",
        "0.1234 CAD",
    ] {
        assert!(
            text.contains(expected),
            "{expected:?} missing:\n{}",
            page.body
        );
    }
    assert!(!page.body.contains("Example Grocer <b>"), "escaped");
    assert!(!text.contains("Unlinked Shop"));
}

//! The browsing web UI through the router (tower `oneshot`), against
//! Postgres with a fake extractor and the in-memory search index.

use anyhow::Context;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use chrono::NaiveDate;
use std::sync::Arc;

use http_body_util::BodyExt;
use mission_control::description::{Description, DescriptionError};
use mission_control::extract::{ExtractError, Extracted, Extractor, FileKind, Method};
use mission_control::http::{AppState, router};
use mission_control::ingest::{Amount, Metadata, Origin, Upload};
use mission_control::search::MemoryIndex;
use mission_control::tokens::{self, Scope};
use mission_control::ui::auth::BasicCredentials;
use sqlx::PgPool;
use test_support::{BOUNDARY, DESCRIPTION, Harness, multipart};
use tower::ServiceExt;

const MAX_UPLOAD: usize = 4096;

struct Ui {
    db: PgPool,
    harness: Harness,
    basic_auth: Option<BasicCredentials>,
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
    fn new(db: PgPool) -> anyhow::Result<Self> {
        let harness = Harness::basic(&db)?;
        Ok(Self {
            db,
            harness,
            basic_auth: None,
        })
    }

    fn with_basic_auth(db: PgPool, user: &str, password: &str) -> anyhow::Result<Self> {
        Ok(Self {
            basic_auth: Some(BasicCredentials::new(user, password)),
            ..Self::new(db)?
        })
    }

    fn extracting(db: PgPool, markdown: &'static str) -> anyhow::Result<Self> {
        let extractor = Arc::new(MarkdownExtractor(markdown));
        let harness = Harness::new(&db, extractor, MemoryIndex::default())?;
        Ok(Self {
            db,
            harness,
            basic_auth: None,
        })
    }

    fn state(&self) -> AppState {
        AppState {
            ui_basic_auth: self.basic_auth.clone(),
            ..self.harness.state(&self.db, MAX_UPLOAD)
        }
    }

    async fn send(&self, request: Request<Body>) -> anyhow::Result<Page> {
        let response = router(self.state()).oneshot(request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.into_body().collect().await?.to_bytes();
        Ok(Page {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }

    /// `POST /upload` with a multipart body and extra headers.
    async fn upload(&self, body: Vec<u8>, headers: &[(&str, &str)]) -> anyhow::Result<Page> {
        let mut request = Request::post("/upload").header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={BOUNDARY}"),
        );
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(request.body(Body::from(body))?).await
    }

    async fn get(&self, path: &str) -> anyhow::Result<Page> {
        self.send(Request::get(path).body(Body::empty())?).await
    }

    /// Ingest `bytes` as `filename` with `metadata`; returns the document id.
    async fn add(&self, filename: &str, bytes: &[u8], metadata: Metadata) -> anyhow::Result<i64> {
        self.add_described(filename, bytes, Some(DESCRIPTION), metadata)
            .await
    }

    /// Like [`add`](Self::add) with a given description (`None`: like an inbox drop).
    async fn add_described(
        &self,
        filename: &str,
        bytes: &[u8],
        description: Option<&str>,
        metadata: Metadata,
    ) -> anyhow::Result<i64> {
        // No description: an inbox drop, which is exempt from the rules.
        let (description, origin) = match description {
            Some(text) => (Ok(Description::parse(text)?), Origin::Client),
            None => (Err(DescriptionError::Missing), Origin::Inbox),
        };
        let upload = Upload {
            filename: filename.into(),
            bytes: bytes.to_vec(),
            description,
            metadata,
            origin,
            source: "test-bot".into(),
            extra: serde_json::Map::new(),
        };
        Ok(self.harness.ingestor.ingest(upload).await?.document_id)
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
            currency: Some("CAD".into()),
        }],
        tags: vec!["utilities".into(), "2026".into()],
    }
}

#[sqlx::test]
async fn document_page_shows_metadata_and_extracted_text(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let id = ui.add("hydro.pdf", b"%PDF-1.4 hydro", bill()).await?;

    let page = ui.get(&format!("/documents/{id}")).await?;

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
    Ok(())
}

#[sqlx::test]
async fn document_page_escapes_html_in_markdown_and_metadata(db: PgPool) -> anyhow::Result<()> {
    let markdown = "# Statement\n\n\
        <script>alert('md')</script>\n\n\
        Inline <img src=\"x\" onerror=\"alert('img')\"> html.\n\n\
        [click](javascript:alert('link')) and [site](https://example.com/a)\n\n\
        ![tracker](https://tracker.example.com/pixel.png)\n\n\
        <div hx-get=\"/upload\" hx-trigger=\"load\">htmx</div>\n";
    let ui = Ui::extracting(db, markdown)?;
    let metadata = Metadata {
        title: Some("<script>alert('title')</script>".into()),
        correspondent: Some("\"><img src=x onerror=alert('meta')>".into()),
        tags: vec!["<b>tag</b>".into()],
        ..Metadata::default()
    };
    let id = ui
        .add("<svg onload=alert(1)>.pdf", b"%PDF-1.4 xss", metadata)
        .await?;

    let page = ui.get(&format!("/documents/{id}")).await?;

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
    Ok(())
}

impl Page {
    fn header(&self, name: header::HeaderName) -> anyhow::Result<&str> {
        let value = self
            .headers
            .get(&name)
            .with_context(|| format!("no {name} header"))?;
        Ok(value.to_str()?)
    }
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR fake image";

#[sqlx::test]
async fn pdfs_and_images_are_shown_inline_from_the_file_route(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let pdf = ui.add("bill.pdf", b"%PDF-1.4 bill", bill()).await?;
    let png = ui.add("receipt.png", PNG, Metadata::default()).await?;

    let page = ui.get(&format!("/documents/{pdf}")).await?;
    assert!(
        page.body
            .contains(&format!(r#"<iframe src="/documents/{pdf}/file""#)),
        "{}",
        page.body
    );
    let file = ui.get(&format!("/documents/{pdf}/file")).await?;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(file.body, "%PDF-1.4 bill");
    assert_eq!(file.header(header::CONTENT_TYPE)?, "application/pdf");
    assert_eq!(file.header(header::X_CONTENT_TYPE_OPTIONS)?, "nosniff");
    assert!(
        file.header(header::CONTENT_DISPOSITION)?
            .starts_with("inline; filename=\"bill.pdf\"")
    );

    let page = ui.get(&format!("/documents/{png}")).await?;
    assert!(
        page.body
            .contains(&format!(r#"<img src="/documents/{png}/file""#))
    );
    let file = ui.get(&format!("/documents/{png}/file")).await?;
    assert_eq!(file.header(header::CONTENT_TYPE)?, "image/png");
    Ok(())
}

#[sqlx::test]
async fn other_files_are_offered_as_downloads_only(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let csv = ui
        .add(
            "export.csv",
            b"date,amount\n2026-01-01,5\n",
            Metadata::default(),
        )
        .await?;

    let page = ui.get(&format!("/documents/{csv}")).await?;
    assert!(!page.body.contains("<iframe"));
    assert!(
        page.body
            .contains(&format!(r#"href="/documents/{csv}/file""#))
    );

    let file = ui.get(&format!("/documents/{csv}/file")).await?;
    assert_eq!(file.status, StatusCode::OK);
    assert_eq!(
        file.header(header::CONTENT_TYPE)?,
        "application/octet-stream"
    );
    assert_eq!(file.header(header::X_CONTENT_TYPE_OPTIONS)?, "nosniff");
    assert!(
        file.header(header::CONTENT_DISPOSITION)?
            .starts_with("attachment; filename=\"export.csv\"")
    );
    Ok(())
}

#[sqlx::test]
async fn unknown_documents_are_404(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    assert_eq!(
        ui.get("/documents/999").await?.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ui.get("/documents/999/file").await?.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        ui.get("/documents/abc").await?.status,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[sqlx::test]
async fn document_page_lists_linked_records(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db.clone())?;
    let id = ui
        .add("statement.pdf", b"%PDF-1.4 statement", bill())
        .await?;
    let records: Vec<mission_control::records::NewRecord> =
        serde_json::from_value(serde_json::json!([
            {"kind": "transaction", "external_id": "t-1", "occurred_on": "2026-03-02",
             "amount": "-12.50", "currency": "CAD", "counterparty": "Example Grocer <b>",
             "description": "weekly shop", "document_id": id},
            {"kind": "usage", "external_id": "u-1", "occurred_on": "2026-03-31",
             "amount": "0.1234", "currency": "CAD", "document_id": id},
            {"kind": "transaction", "external_id": "other", "occurred_on": "2026-03-03",
             "amount": "-1.00", "currency": "CAD", "counterparty": "Unlinked Shop"}
        ]))
        .unwrap();
    mission_control::records::upsert(&db, ui.harness.index.as_ref(), "bank-bot", records)
        .await
        .unwrap();

    let page = ui.get(&format!("/documents/{id}")).await?;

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
    Ok(())
}

/// Three documents: two utility bills for different owners and a bank
/// statement.
async fn library(ui: &Ui) -> anyhow::Result<[i64; 3]> {
    let march = ui.add("hydro-march.pdf", b"%PDF-1.4 march", bill()).await?;
    let april = ui
        .add(
            "hydro-april.pdf",
            b"%PDF-1.4 april",
            Metadata {
                title: Some("Hydro bill April".into()),
                doc_date: NaiveDate::from_ymd_opt(2026, 4, 30),
                owner: Some("Alex Example".into()),
                ..bill()
            },
        )
        .await?;
    let statement = ui
        .add(
            "statement.pdf",
            b"%PDF-1.4 statement",
            Metadata {
                title: Some("Chequing statement".into()),
                correspondent: Some("Example Bank".into()),
                doc_type: Some("statement".into()),
                doc_date: NaiveDate::from_ymd_opt(2026, 4, 1),
                amounts: vec![Amount {
                    label: Some("balance".into()),
                    amount: "1200.00".into(),
                    currency: Some("CAD".into()),
                }],
                ..Metadata::default()
            },
        )
        .await?;
    Ok([march, april, statement])
}

/// Ids of the documents a results list links to, in order.
fn linked_ids(html: &str) -> Vec<i64> {
    html.split("href=\"/documents/")
        .skip(1)
        .filter_map(|rest| {
            let id = rest.split('"').next()?;
            id.parse().ok()
        })
        .collect()
}

#[sqlx::test]
async fn search_page_finds_documents_by_text_and_filters(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let [march, april, statement] = library(&ui).await?;

    let cases: [(&str, Vec<i64>); 8] = [
        ("/", vec![march, april, statement]),
        ("/?q=hydro", vec![march, april]),
        ("/?q=chequing", vec![statement]),
        ("/?q=&doc_type=statement", vec![statement]),
        (
            "/?q=hydro&correspondent=Example+Utility&owner=Alex+Example",
            vec![april],
        ),
        ("/?date_from=2026-04-01&date_to=2026-04-15", vec![statement]),
        (
            "/?q=hydro&doc_type=&correspondent=&owner=&date_from=&date_to=",
            vec![march, april],
        ),
        ("/?q=nothing-matches", vec![]),
    ];
    for (path, expected) in cases {
        let page = ui.get(path).await?;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        assert!(
            page.body.starts_with("<!doctype html>"),
            "{path}: a full page"
        );
        assert_eq!(linked_ids(&page.body), expected, "{path}");
    }
    Ok(())
}

#[sqlx::test]
async fn search_page_keeps_the_query_in_the_form(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let page = ui.get("/?q=%22%3E%3Cscript%3E&doc_type=bill").await?;
    assert!(!page.body.contains("\"><script>"));
    assert!(
        unescape(&page.body).contains(r#"value=""><script>""#),
        "{}",
        page.body
    );
    assert!(page.body.contains(r#"value="bill""#));
    Ok(())
}

#[sqlx::test]
async fn htmx_search_requests_get_only_the_results(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let [march, april, _] = library(&ui).await?;

    let request = Request::get("/?q=hydro")
        .header("HX-Request", "true")
        .body(Body::empty())
        .unwrap();
    let page = ui.send(request).await?;

    assert_eq!(page.status, StatusCode::OK);
    assert!(!page.body.contains("<html"), "a fragment:\n{}", page.body);
    assert_eq!(linked_ids(&page.body), [march, april]);
    assert_eq!(page.header(header::VARY)?, "HX-Request");
    Ok(())
}

#[sqlx::test]
async fn search_page_rejects_bad_dates(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let page = ui.get("/?date_from=31/03/2026").await?;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.body.contains("date_from"), "{}", page.body);
    Ok(())
}

#[sqlx::test]
async fn filters_suggest_known_types_correspondents_and_owners(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    library(&ui).await?;
    let page = ui.get("/").await?;
    for option in [
        "bill",
        "statement",
        "Example Utility",
        "Example Bank",
        "Sam Example",
        "Alex Example",
    ] {
        assert!(
            page.body.contains(&format!(r#"<option value="{option}">"#)),
            "{option:?} not suggested:\n{}",
            page.body
        );
    }
    Ok(())
}

#[sqlx::test]
async fn document_list_filters_newest_first(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let [march, april, statement] = library(&ui).await?;
    let undated = ui
        .add("note.pdf", b"%PDF-1.4 note", Metadata::default())
        .await?;

    let cases: [(&str, Vec<i64>); 5] = [
        ("/documents", vec![april, statement, march, undated]),
        ("/documents?doc_type=bill", vec![april, march]),
        ("/documents?correspondent=Example+Bank", vec![statement]),
        ("/documents?owner=Sam+Example&doc_type=", vec![march]),
        (
            "/documents?date_from=2026-04-01&date_to=2026-04-30",
            vec![april, statement],
        ),
    ];
    for (path, expected) in cases {
        let page = ui.get(path).await?;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        assert_eq!(linked_ids(&page.body), expected, "{path}");
    }
    assert_eq!(
        ui.get("/documents?date_to=soon").await?.status,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[sqlx::test]
async fn document_list_is_paginated_and_keeps_filters(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let mut ids = Vec::new();
    for n in 1..=27 {
        let metadata = Metadata {
            doc_type: Some("receipt".into()),
            doc_date: NaiveDate::from_ymd_opt(2026, 1, n),
            amounts: vec![Amount {
                label: Some("total".into()),
                amount: format!("{n}.00"),
                currency: Some("CAD".into()),
            }],
            ..Metadata::default()
        };
        ids.push(
            ui.add(
                &format!("r{n}.pdf"),
                format!("%PDF r{n}").as_bytes(),
                metadata,
            )
            .await?,
        );
    }
    ids.reverse(); // newest first

    let first = ui.get("/documents?doc_type=receipt").await?;
    assert_eq!(linked_ids(&first.body), ids[..25]);
    assert!(
        unescape(&first.body).contains(r#"href="?doc_type=receipt&page=2""#),
        "{}",
        first.body
    );
    assert!(!first.body.contains("page=0"));

    let second = ui.get("/documents?doc_type=receipt&page=2").await?;
    assert_eq!(linked_ids(&second.body), ids[25..]);
    assert!(unescape(&second.body).contains(r#"href="?doc_type=receipt&page=1""#));
    assert!(!second.body.contains("page=3"));

    let fragment = ui
        .send(
            Request::get("/documents?doc_type=receipt&page=2")
                .header("HX-Request", "true")
                .body(Body::empty())
                .unwrap(),
        )
        .await?;
    assert!(!fragment.body.contains("<html"));
    assert_eq!(linked_ids(&fragment.body), ids[25..]);

    assert_eq!(
        ui.get("/documents?page=0").await?.status,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[sqlx::test]
async fn upload_page_has_a_multipart_form(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let page = ui.get("/upload").await?;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(r#"enctype="multipart/form-data""#));
    for field in [
        "file",
        "description",
        "title",
        "correspondent",
        "doc_type",
        "doc_date",
        "owner",
        "amounts",
        "tags",
    ] {
        assert!(page.body.contains(&format!(r#"name="{field}""#)), "{field}");
    }
    Ok(())
}

#[sqlx::test]
async fn uploading_stores_the_document_with_its_metadata(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let body = multipart(
        &[
            ("description", DESCRIPTION),
            ("title", "Water bill"),
            ("correspondent", "Example Water"),
            ("doc_type", "bill"),
            ("doc_date", "2026-05-31"),
            ("owner", "Sam Example"),
            (
                "amounts",
                r#"[{"label": "due", "amount": "38.10", "currency": "cad"}]"#,
            ),
            ("tags", "utilities, water"),
        ],
        Some(("water.pdf", b"%PDF-1.4 water")),
    );

    let page = ui.upload(body, &[]).await?;

    assert_eq!(page.status, StatusCode::CREATED, "{}", page.body);
    assert!(page.body.starts_with("<!doctype html>"));
    let ids = linked_ids(&page.body);
    assert_eq!(ids.len(), 1, "links to the new document:\n{}", page.body);
    assert!(page.body.contains("Stored"));

    let document = ui.get(&format!("/documents/{}", ids[0])).await?;
    for expected in [
        "Water bill",
        "Example Water",
        "2026-05-31",
        "Sam Example",
        "water",
        "ui",
    ] {
        assert!(document.body.contains(expected), "{expected:?}");
    }
    Ok(())
}

#[sqlx::test]
async fn uploading_the_same_bytes_again_points_to_the_existing_document(
    db: PgPool,
) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let existing = ui
        .add("first.pdf", b"%PDF-1.4 same", Metadata::default())
        .await?;

    let page = ui
        .upload(
            multipart(
                &[("description", DESCRIPTION)],
                Some(("again.pdf", b"%PDF-1.4 same")),
            ),
            &[],
        )
        .await?;

    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("already stored"), "{}", page.body);
    assert_eq!(linked_ids(&page.body), [existing]);
    Ok(())
}

#[sqlx::test]
async fn failed_uploads_explain_why(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let file = Some(("a.pdf", b"%PDF-1.4 a".as_slice()));
    let cases = [
        (
            multipart(&[("description", DESCRIPTION), ("title", "no file")], None),
            StatusCode::BAD_REQUEST,
            "file",
        ),
        (
            multipart(&[("description", DESCRIPTION)], Some(("empty.pdf", b""))),
            StatusCode::BAD_REQUEST,
            "empty",
        ),
        (
            multipart(
                &[("description", DESCRIPTION), ("doc_date", "31/05/2026")],
                file,
            ),
            StatusCode::BAD_REQUEST,
            "doc_date",
        ),
        (
            multipart(&[("description", DESCRIPTION), ("source_bot", "x")], file),
            StatusCode::BAD_REQUEST,
            "source_bot",
        ),
        (
            multipart(
                &[("description", DESCRIPTION)],
                Some(("big.pdf", &vec![b'x'; MAX_UPLOAD + 1])),
            ),
            StatusCode::PAYLOAD_TOO_LARGE,
            "larger than",
        ),
    ];
    for (body, status, reason) in cases {
        let page = ui.upload(body, &[]).await?;
        assert_eq!(page.status, status, "{reason}: {}", page.body);
        assert!(
            page.body.contains("<form"),
            "{reason}: the form is shown again"
        );
        assert!(page.body.contains(reason), "{reason}: {}", page.body);
        assert!(linked_ids(&page.body).is_empty());
    }
    Ok(())
}

#[sqlx::test]
async fn htmx_uploads_get_only_the_result(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let page = ui
        .upload(
            multipart(
                &[("description", DESCRIPTION)],
                Some(("x.pdf", b"%PDF-1.4 x")),
            ),
            &[("HX-Request", "true")],
        )
        .await?;
    assert_eq!(page.status, StatusCode::CREATED);
    assert!(!page.body.contains("<form"), "{}", page.body);
    assert_eq!(linked_ids(&page.body).len(), 1);
    Ok(())
}

#[sqlx::test]
async fn pages_load_the_embedded_htmx_and_stylesheet(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let page = ui.get("/").await?;

    for (asset, content_type) in [
        (
            "/static/htmx-2.0.4.min.js",
            "text/javascript; charset=utf-8",
        ),
        ("/static/app.css", "text/css; charset=utf-8"),
    ] {
        assert!(
            page.body.contains(&format!("\"{asset}\"")),
            "{asset} not referenced"
        );
        let file = ui.get(asset).await?;
        assert_eq!(file.status, StatusCode::OK, "{asset}");
        assert_eq!(file.header(header::CONTENT_TYPE)?, content_type);
        assert!(!file.body.is_empty());
        assert!(file.header(header::CACHE_CONTROL)?.contains("max-age"));
    }
    assert!(
        ui.get("/static/htmx-2.0.4.min.js")
            .await?
            .body
            .contains("htmx")
    );
    assert_eq!(
        ui.get("/static/other.js").await?.status,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[sqlx::test]
async fn ui_responses_carry_security_headers(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let id = ui.add("bill.pdf", b"%PDF-1.4 bill", bill()).await?;

    let paths = [
        "/".to_owned(),
        "/documents".to_owned(),
        format!("/documents/{id}"),
        "/documents/999".to_owned(),
        "/upload".to_owned(),
        "/static/app.css".to_owned(),
        format!("/documents/{id}/file"),
    ];
    for path in &paths {
        let page = ui.get(path).await?;
        assert_eq!(
            page.header(header::X_CONTENT_TYPE_OPTIONS)?,
            "nosniff",
            "{path}"
        );
        assert_eq!(
            page.header(header::X_FRAME_OPTIONS)?,
            "SAMEORIGIN",
            "{path}"
        );
        assert_eq!(
            page.header(header::REFERRER_POLICY)?,
            "same-origin",
            "{path}"
        );
        let csp = page.header(header::CONTENT_SECURITY_POLICY)?;
        assert!(csp.contains("frame-ancestors 'self'"), "{path}: {csp}");
    }

    // HTML pages: only same-origin scripts, styles, images and frames; no
    // inline script, no plugins.
    let csp = ui.get("/").await?.headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_owned();
    for directive in [
        "default-src 'none'",
        "script-src 'self'",
        "style-src 'self'",
        "img-src 'self'",
        "frame-src 'self'",
        "connect-src 'self'",
        "form-action 'self'",
        "base-uri 'none'",
    ] {
        assert!(csp.contains(directive), "{directive} missing from {csp}");
    }
    assert!(!csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"));
    Ok(())
}

#[sqlx::test]
async fn cross_site_uploads_are_refused(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let host = ("Host", "records.example.com:8080");
    let cases: [(&[(&str, &str)], StatusCode); 8] = [
        (
            &[host, ("Origin", "https://evil.example.net")],
            StatusCode::FORBIDDEN,
        ),
        (
            &[host, ("Origin", "http://records.example.com:9999")],
            StatusCode::FORBIDDEN,
        ),
        (&[host, ("Origin", "null")], StatusCode::FORBIDDEN),
        (
            &[("Origin", "http://records.example.com:8080")],
            StatusCode::FORBIDDEN,
        ),
        (
            &[host, ("Sec-Fetch-Site", "cross-site")],
            StatusCode::FORBIDDEN,
        ),
        (
            &[host, ("Sec-Fetch-Site", "same-site")],
            StatusCode::FORBIDDEN,
        ),
        (
            &[host, ("Origin", "http://Records.Example.com:8080")],
            StatusCode::CREATED,
        ),
        // Not a browser (curl, scripts): nothing to check.
        (&[host], StatusCode::OK),
    ];
    for (headers, status) in cases {
        let body = multipart(
            &[("description", DESCRIPTION)],
            Some(("x.pdf", b"%PDF-1.4 x")),
        );
        let page = ui.upload(body, headers).await?;
        assert_eq!(page.status, status, "{headers:?}: {}", page.body);
    }
    let listed = linked_ids(&ui.get("/documents").await?.body);
    assert_eq!(listed.len(), 1, "only the same-origin upload is stored");
    Ok(())
}

fn basic(user: &str, password: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    format!("Basic {encoded}")
}

fn get_with(path: &str, headers: &[(&str, &str)]) -> anyhow::Result<Request<Body>> {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    Ok(request.body(Body::empty())?)
}

#[sqlx::test]
async fn basic_auth_guards_every_ui_route_when_configured(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::with_basic_auth(db, "operator", "correct horse")?;
    let id = ui.add("bill.pdf", b"%PDF-1.4 bill", bill()).await?;
    let paths = [
        "/".to_owned(),
        "/documents".to_owned(),
        format!("/documents/{id}"),
        format!("/documents/{id}/file"),
        "/upload".to_owned(),
        "/static/app.css".to_owned(),
    ];
    let good = basic("operator", "correct horse");
    let refused = [
        None,
        Some(basic("operator", "wrong")),
        Some(basic("intruder", "correct horse")),
        Some(basic("operator", "correct horse!")),
        Some("Basic not-base64!".to_owned()),
        Some("Bearer correct horse".to_owned()),
    ];

    for path in &paths {
        for authorization in &refused {
            let headers: Vec<(&str, &str)> = authorization
                .iter()
                .map(|value| ("Authorization", value.as_str()))
                .collect();
            let page = ui.send(get_with(path, &headers)?).await?;
            assert_eq!(
                page.status,
                StatusCode::UNAUTHORIZED,
                "{path} {authorization:?}"
            );
            assert_eq!(
                page.header(header::WWW_AUTHENTICATE)?,
                r#"Basic realm="mission-control", charset="UTF-8""#
            );
            assert!(!page.body.contains("Hydro"), "{path}: nothing leaks");
        }
        let page = ui
            .send(get_with(path, &[("Authorization", &good)])?)
            .await?;
        assert_eq!(page.status, StatusCode::OK, "{path}");
    }

    let upload = ui
        .upload(
            multipart(
                &[("description", DESCRIPTION)],
                Some(("x.pdf", b"%PDF-1.4 x")),
            ),
            &[],
        )
        .await?;
    assert_eq!(upload.status, StatusCode::UNAUTHORIZED);
    let upload = ui
        .upload(
            multipart(
                &[("description", DESCRIPTION)],
                Some(("x.pdf", b"%PDF-1.4 x")),
            ),
            &[("Authorization", &good)],
        )
        .await?;
    assert_eq!(upload.status, StatusCode::CREATED);
    Ok(())
}

#[sqlx::test]
async fn basic_auth_leaves_health_and_the_apis_to_their_own_auth(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::with_basic_auth(db.clone(), "operator", "correct horse")?;
    let id = ui.add("bill.pdf", b"%PDF-1.4 bill", bill()).await?;
    let token = tokens::create(&db, "reader-bot", &[Scope::Read])
        .await
        .unwrap();
    let bearer = format!("Bearer {token}");

    assert_eq!(ui.get("/healthz").await?.status, StatusCode::OK);
    assert_eq!(ui.get("/readyz").await?.status, StatusCode::OK);

    let api = ui
        .send(get_with(
            &format!("/api/documents/{id}"),
            &[("Authorization", &bearer)],
        )?)
        .await?;
    assert_eq!(api.status, StatusCode::OK);
    let api = ui.get(&format!("/api/documents/{id}")).await?;
    assert_eq!(api.status, StatusCode::UNAUTHORIZED);
    assert_eq!(api.header(header::WWW_AUTHENTICATE)?, "Bearer");

    let v1 = ui
        .send(get_with(
            &format!("/api/v1/documents/{id}"),
            &[("Authorization", &bearer)],
        )?)
        .await?;
    assert_eq!(v1.status, StatusCode::OK);
    Ok(())
}

#[sqlx::test]
async fn search_page_explains_when_the_index_is_down(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::new(&db, test_support::ok_extractor(), MemoryIndex::failing())?;
    let ui = Ui {
        db,
        harness,
        basic_auth: None,
    };
    let page = ui.get("/?q=hydro").await?;
    assert_eq!(page.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(page.body.contains("Search is unavailable"), "{}", page.body);
    assert!(page.body.contains(r#"href="/documents""#));
    assert!(
        page.body.contains("<form"),
        "the search form is still shown"
    );
    Ok(())
}

#[sqlx::test]
async fn document_page_shows_the_full_description(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let long = format!(
        "Lease agreement for the flat. {}",
        "Clause text. ".repeat(20)
    );
    let id = ui
        .add_described(
            "lease.pdf",
            b"%PDF-1.4 lease",
            Some(&long),
            Metadata::default(),
        )
        .await?;

    let page = ui.get(&format!("/documents/{id}")).await?;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(long.trim()), "{}", page.body);
    assert!(
        !page.body.contains('…'),
        "not truncated on the document page"
    );
    Ok(())
}

#[sqlx::test]
async fn a_document_without_a_description_shows_none(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let id = ui
        .add_described("scan.pdf", b"%PDF-1.4 scan", None, Metadata::default())
        .await?;

    let detail = ui.get(&format!("/documents/{id}")).await?;
    assert_eq!(detail.status, StatusCode::OK);
    assert!(
        !detail.body.contains(r#"class="description""#),
        "{}",
        detail.body
    );
    let list = ui.get("/documents").await?;
    assert_eq!(linked_ids(&list.body), [id]);
    assert!(
        !list.body.contains(r#"class="description""#),
        "{}",
        list.body
    );
    Ok(())
}

#[sqlx::test]
async fn lists_show_descriptions_truncated_to_160_characters(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let long = format!("{} {}", "a".repeat(150), "b".repeat(50));
    // Two-byte characters: cutting at a byte offset would split one.
    let accented = "é".repeat(200);
    ui.add_described(
        "long.pdf",
        b"%PDF-1.4 long",
        Some(&long),
        Metadata::default(),
    )
    .await?;
    ui.add_described(
        "accented.pdf",
        b"%PDF-1.4 acc",
        Some(&accented),
        Metadata::default(),
    )
    .await?;
    ui.add_described(
        "short.pdf",
        b"%PDF-1.4 short",
        Some("A short one."),
        Metadata::default(),
    )
    .await?;

    let expected_long = format!("{} {}…", "a".repeat(150), "b".repeat(9));
    let expected_accented = format!("{}…", "é".repeat(160));
    for path in ["/documents", "/?q="] {
        let page = ui.get(path).await?;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        let text = unescape(&page.body);
        assert!(text.contains(&expected_long), "{path}: {}", page.body);
        assert!(!text.contains(&long), "{path}: the full text is not shown");
        assert!(text.contains(&expected_accented), "{path}: {}", page.body);
        assert!(
            text.contains(">A short one.<"),
            "{path}: no ellipsis when it fits"
        );
    }
    Ok(())
}

#[sqlx::test]
async fn descriptions_are_escaped(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let evil = "<script>alert('d')</script><img src=x onerror=alert(1)>";
    let id = ui
        .add_described("x.pdf", b"%PDF-1.4 x", Some(evil), Metadata::default())
        .await?;

    for path in [
        format!("/documents/{id}"),
        "/documents".into(),
        "/?q=".into(),
    ] {
        let page = ui.get(&path).await?;
        assert!(
            !page.body.contains("<script>alert"),
            "{path}: {}",
            page.body
        );
        assert!(!page.body.contains("<img src=x"), "{path}: {}", page.body);
        assert!(unescape(&page.body).contains(evil), "{path}: shown as text");
    }
    Ok(())
}

#[sqlx::test]
async fn the_upload_form_requires_a_description(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let form = ui.get("/upload").await?;
    let textarea = form
        .body
        .split("<textarea")
        .nth(1)
        .and_then(|rest| rest.split('>').next())
        .unwrap_or_else(|| panic!("no textarea: {}", form.body));
    assert!(textarea.contains(r#"name="description""#), "{textarea}");
    assert!(textarea.contains("required"), "{textarea}");
    assert!(textarea.contains(r#"maxlength="2000""#), "{textarea}");

    let file = Some(("x.pdf", b"%PDF-1.4 x".as_slice()));
    for (fields, error) in [
        (
            vec![("title", "No description")],
            "description is required: a short plain-text summary of the file",
        ),
        (
            vec![("description", "   ")],
            "description must not be blank",
        ),
    ] {
        let page = ui.upload(multipart(&fields, file), &[]).await?;
        assert_eq!(page.status, StatusCode::BAD_REQUEST, "{}", page.body);
        assert!(page.body.contains("<form"), "the form is shown again");
        assert!(page.body.contains(error), "{error}: {}", page.body);
        assert!(linked_ids(&page.body).is_empty());
    }

    let stored = ui
        .upload(
            multipart(&[("description", "  Receipt for the new bike.  ")], file),
            &[],
        )
        .await?;
    assert_eq!(stored.status, StatusCode::CREATED, "{}", stored.body);
    let id = linked_ids(&stored.body)[0];
    let page = ui.get(&format!("/documents/{id}")).await?;
    assert!(
        page.body.contains(">Receipt for the new bike.<"),
        "{}",
        page.body
    );
    Ok(())
}

/// The form has no rules of its own: the server's rejections are shown
/// under the form, which is rendered again, and nothing is stored.
#[sqlx::test]
async fn the_upload_form_shows_the_servers_rule_errors(db: PgPool) -> anyhow::Result<()> {
    let ui = Ui::new(db)?;
    let file = Some(("x.pdf", b"%PDF-1.4 x".as_slice()));
    for (fields, error) in [
        (
            vec![("description", DESCRIPTION), ("doc_type", "Receipt")],
            r#"doc_type "receipt" needs at least one amount"#,
        ),
        (
            vec![
                ("description", DESCRIPTION),
                ("doc_type", "statement"),
                (
                    "amounts",
                    r#"[{"label": "due", "amount": "5", "currency": "CAD"}]"#,
                ),
            ],
            r#"doc_type "statement" needs its closing balance"#,
        ),
        (
            vec![
                ("description", DESCRIPTION),
                ("amounts", r#"[{"amount": "1.00001", "currency": "CAD"}]"#),
            ],
            r#"amount "1.00001" has more than 4 decimal places"#,
        ),
    ] {
        for htmx in [&[][..], &[("HX-Request", "true")][..]] {
            let page = ui.upload(multipart(&fields, file), htmx).await?;
            assert_eq!(page.status, StatusCode::BAD_REQUEST, "{}", page.body);
            assert!(
                unescape(&page.body).contains(error),
                "{error}: {}",
                page.body
            );
            assert_eq!(page.body.contains("<form"), htmx.is_empty());
            assert!(linked_ids(&page.body).is_empty());
        }
    }
    Ok(())
}

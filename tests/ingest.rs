//! The ingest service against a real Postgres, with fake extraction and an
//! in-memory search index (plus one end-to-end run through anydoc).

use anyhow::Context;
use std::sync::Arc;

use chrono::NaiveDate;
use image::RgbImage;
use mission_control::description::{Description, DescriptionError};
use mission_control::extract::ocr::{Ocr, OcrError};
use mission_control::extract::{ExtractError, LocalExtractor};
use mission_control::ingest::{Amount, IngestError, Ingested, Metadata, Origin, Upload};
use mission_control::search::{self, MemoryIndex};
use mission_control::validation::Rejection;
use sqlx::PgPool;
use test_support::{FakeExtractor, Harness, pdf};

fn upload(filename: &str, bytes: &[u8]) -> anyhow::Result<Upload> {
    Ok(Upload {
        filename: filename.into(),
        bytes: bytes.to_vec(),
        description: Ok(Description::parse("A test document.")?),
        metadata: Metadata::default(),
        origin: Origin::Client,
        source: "test-bot".into(),
        extra: serde_json::Map::new(),
    })
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    sha256: String,
    file_ref: String,
    mime: String,
    original_filename: String,
    size_bytes: i64,
    correspondent: Option<String>,
    doc_date: Option<NaiveDate>,
    owner: Option<String>,
    amounts: serde_json::Value,
    tags: Vec<String>,
    markdown: Option<String>,
    extraction_method: String,
    extraction_status: String,
    extraction_error: Option<String>,
    source: Option<String>,
}

async fn document(db: &PgPool, id: i64) -> anyhow::Result<Row> {
    Ok(sqlx::query_as(
        "SELECT d.sha256, d.file_ref, d.mime, d.original_filename, d.size_bytes, d.correspondent,
                d.doc_date, p.name AS owner, d.amounts, d.tags, d.markdown, d.extraction_method,
                d.extraction_status, d.extraction_error, d.source
         FROM documents d LEFT JOIN people p ON p.id = d.owner_id WHERE d.id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await?)
}

async fn jobs(db: &PgPool) -> anyhow::Result<Vec<(String, Option<i64>, Option<String>, bool)>> {
    Ok(sqlx::query_as(
        "SELECT status, document_id, error, finished_at IS NOT NULL
         FROM ingestion_jobs ORDER BY id",
    )
    .fetch_all(db)
    .await?)
}

async fn count(db: &PgPool, table: &str) -> anyhow::Result<i64> {
    Ok(
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(db)
            .await?,
    )
}

#[sqlx::test]
async fn ingest_stores_extracts_inserts_and_indexes(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let pdf = pdf::with_pages(&[pdf::Page::Text("hello")]);
    let mut up = upload("../Hydro Bill.PDF", &pdf)?;
    up.metadata = Metadata {
        title: Some("March bill".into()),
        correspondent: Some(" Example Utility ".into()),
        doc_type: Some("bill".into()),
        doc_date: NaiveDate::from_ymd_opt(2026, 3, 31),
        owner: Some("Owner A".into()),
        amounts: vec![Amount {
            label: Some("total".into()),
            amount: "84.20".into(),
            currency: Some("cad".into()),
        }],
        tags: vec!["utilities".into(), "utilities".into()],
    };

    let ingested = harness.ingestor.ingest(up).await.unwrap();
    assert!(!ingested.duplicate);

    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.sha256, mission_control::digest::sha256_hex(&pdf));
    assert_eq!(row.file_ref, format!("{}/{}", &row.sha256[..2], row.sha256));
    assert_eq!(row.mime, "application/pdf");
    assert_eq!(row.original_filename, "Hydro Bill.PDF");
    assert_eq!(row.size_bytes, pdf.len() as i64);
    assert_eq!(row.correspondent.as_deref(), Some("Example Utility"));
    assert_eq!(row.doc_date, NaiveDate::from_ymd_opt(2026, 3, 31));
    assert_eq!(row.owner.as_deref(), Some("Owner A"));
    assert_eq!(
        row.amounts,
        serde_json::json!([{"label": "total", "amount": "84.20", "currency": "CAD"}])
    );
    assert_eq!(row.tags, ["utilities"]);
    assert_eq!(row.markdown, Some(format!("extracted {} bytes", pdf.len())));
    assert_eq!(
        (
            row.extraction_method.as_str(),
            row.extraction_status.as_str()
        ),
        ("anydoc", "succeeded")
    );
    assert_eq!(row.source.as_deref(), Some("test-bot"));

    let stored = std::fs::read(harness.originals.path().join(&row.file_ref)).unwrap();
    assert_eq!(stored, pdf);

    assert_eq!(
        jobs(&db).await?,
        [("succeeded".into(), Some(ingested.document_id), None, true)]
    );

    let indexed = harness.index.documents();
    assert_eq!(indexed.len(), 1);
    assert_eq!(indexed[0].id, ingested.document_id);
    assert_eq!(indexed[0].owner.as_deref(), Some("Owner A"));
    assert_eq!(indexed[0].doc_date.as_deref(), Some("2026-03-31"));
    assert_eq!(indexed[0].doc_date_ts, Some(1_774_915_200));
    assert_eq!(indexed[0].markdown, row.markdown);
    Ok(())
}

#[sqlx::test]
async fn same_bytes_are_deduplicated(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let mut first = upload("a.pdf", b"%PDF-1.4 same bytes")?;
    first.metadata.correspondent = Some("First".into());
    let mut second = upload("b.pdf", b"%PDF-1.4 same bytes")?;
    second.metadata.correspondent = Some("Second".into());

    let a = harness.ingestor.ingest(first).await.unwrap();
    let b = harness.ingestor.ingest(second).await.unwrap();

    assert!(!a.duplicate);
    assert!(b.duplicate);
    assert_eq!(a.document_id, b.document_id);
    assert_eq!(count(&db, "documents").await?, 1);
    let row = document(&db, a.document_id).await?;
    assert_eq!(row.correspondent.as_deref(), Some("First"));
    assert_eq!(row.original_filename, "a.pdf");
    // Both attempts are recorded and point at the one document.
    assert_eq!(
        jobs(&db).await?,
        [
            ("succeeded".into(), Some(a.document_id), None, true),
            ("succeeded".into(), Some(a.document_id), None, true),
        ]
    );
    Ok(())
}

#[sqlx::test]
async fn extraction_failures_keep_the_document(db: PgPool) -> anyhow::Result<()> {
    let failing = FakeExtractor(Err(ExtractError::Failed("corrupt file".into())));
    let harness = Harness::new(&db, Arc::new(failing), MemoryIndex::default())?;
    let ingested = harness
        .ingestor
        .ingest(upload("x.pdf", b"%PDF broken")?)
        .await
        .unwrap();
    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.extraction_status, "failed");
    assert_eq!(row.extraction_method, "none");
    assert_eq!(row.extraction_error.as_deref(), Some("corrupt file"));
    assert_eq!(row.markdown, None);

    let unsupported = FakeExtractor(Err(ExtractError::Unsupported("plain text".into())));
    let harness = Harness::new(&db, Arc::new(unsupported), MemoryIndex::default())?;
    let ingested = harness
        .ingestor
        .ingest(upload("notes.txt", b"just text")?)
        .await
        .unwrap();
    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.extraction_status, "unsupported");
    assert_eq!(row.mime, "application/octet-stream");
    Ok(())
}

#[sqlx::test]
async fn a_search_outage_does_not_fail_the_ingest(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::new(&db, test_support::ok_extractor(), MemoryIndex::failing())?;
    let ingested = harness
        .ingestor
        .ingest(upload("a.pdf", b"%PDF-1.4 x")?)
        .await
        .unwrap();
    assert_eq!(count(&db, "documents").await?, 1);
    assert_eq!(jobs(&db).await?[0].0, "succeeded");
    assert!(!ingested.duplicate);
    Ok(())
}

/// The code and message of a refused upload.
fn rejection(result: Result<Ingested, IngestError>) -> (&'static str, String) {
    match result {
        Err(IngestError::Rejected(rejection)) => (rejection.code().as_str(), rejection.to_string()),
        other => panic!("not refused: {other:?}"),
    }
}

#[sqlx::test]
async fn invalid_uploads_are_rejected_before_any_work(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let empty = harness.ingestor.ingest(upload("a.pdf", b"")?).await;
    assert!(matches!(
        empty,
        Err(IngestError::Rejected(Rejection::EmptyFile))
    ));

    let mut bad_amount = upload("a.pdf", b"%PDF")?;
    bad_amount.metadata.amounts = vec![cad(None, "ten")];
    let bad = harness.ingestor.ingest(bad_amount).await;
    assert_eq!(
        rejection(bad),
        (
            "invalid_amount",
            "amount \"ten\" is not a decimal number like \"-12.50\"".to_owned()
        )
    );

    let mut no_description = upload("a.pdf", b"%PDF")?;
    no_description.description = Err(DescriptionError::Missing);
    let refused = harness.ingestor.ingest(no_description).await;
    assert_eq!(
        rejection(refused),
        (
            "description_required",
            "description is required: a short plain-text summary of the file".to_owned()
        )
    );

    let mut bill = upload("a.pdf", b"%PDF")?;
    bill.metadata.doc_type = Some("Bill".into());
    let refused = harness.ingestor.ingest(bill).await;
    assert_eq!(rejection(refused).0, "amounts_required");

    assert_eq!(count(&db, "ingestion_jobs").await?, 0);
    assert_eq!(count(&db, "documents").await?, 0);
    Ok(())
}

fn cad(label: Option<&str>, amount: &str) -> Amount {
    Amount {
        label: label.map(str::to_owned),
        amount: amount.into(),
        currency: Some("CAD".into()),
    }
}

/// Re-uploading stored bytes returns the stored document without the
/// required-field rules: no description, a bill without amounts and a
/// too precise amount are all fine. The format checks that ran before
/// the rules existed still come first.
#[sqlx::test]
async fn a_duplicate_is_returned_without_the_required_field_rules(
    db: PgPool,
) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let mut first = upload("bill.pdf", b"%PDF-1.4 bill")?;
    first.metadata.doc_type = Some("bill".into());
    first.metadata.amounts = vec![cad(Some("due"), "61.20")];
    let stored = harness.ingestor.ingest(first).await?;

    let mut again = upload("again.pdf", b"%PDF-1.4 bill")?;
    again.description = Err(DescriptionError::Missing);
    again.metadata.doc_type = Some("bill".into());
    let duplicate = harness.ingestor.ingest(again.clone()).await?;
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.document_id, stored.document_id);

    again.metadata.amounts = vec![cad(None, "1.00001")];
    let duplicate = harness.ingestor.ingest(again.clone()).await?;
    assert_eq!(duplicate.document_id, stored.document_id);

    // A description over the limit is never accepted.
    let mut too_long = again.clone();
    too_long.description = Description::parse(&"x".repeat(2001));
    assert_eq!(
        rejection(harness.ingestor.ingest(too_long).await),
        (
            "invalid_request",
            "description is 2001 characters long; the maximum is 2000".to_owned()
        )
    );

    again.metadata.amounts = vec![cad(None, "1,00")];
    let refused = harness.ingestor.ingest(again).await;
    assert!(
        matches!(
            refused,
            Err(IngestError::Rejected(Rejection::InvalidAmount(_)))
        ),
        "{refused:?}"
    );
    assert_eq!(count(&db, "documents").await?, 1);
    Ok(())
}

async fn description(db: &PgPool, id: i64) -> anyhow::Result<Option<String>> {
    let document = mission_control::documents::get(db, id)
        .await?
        .context("document not found")?;
    Ok(document.description)
}

/// Re-uploading stored bytes with a new description replaces the stored
/// one, in Postgres and in the search index.
#[sqlx::test]
async fn a_duplicate_with_a_new_description_replaces_the_stored_one(
    db: PgPool,
) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let mut first = upload("bill.pdf", b"%PDF-1.4 bill")?;
    first.description = Ok(Description::parse("Water bill for March.")?);
    let stored = harness.ingestor.ingest(first).await?;

    let mut again = upload("bill.pdf", b"%PDF-1.4 bill")?;
    again.description = Ok(Description::parse("Electricity bill for April.")?);
    let duplicate = harness.ingestor.ingest(again).await?;

    assert!(duplicate.duplicate);
    assert_eq!(duplicate.document_id, stored.document_id);
    assert_eq!(
        description(&db, stored.document_id).await?.as_deref(),
        Some("Electricity bill for April.")
    );
    let indexed = harness.index.documents();
    assert_eq!(indexed.len(), 1);
    assert_eq!(
        indexed[0].description.as_deref(),
        Some("Electricity bill for April.")
    );
    Ok(())
}

/// A duplicate without a description (an inbox drop) keeps the stored one.
#[sqlx::test]
async fn a_duplicate_without_a_description_keeps_the_stored_one(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let mut first = upload("bill.pdf", b"%PDF-1.4 bill")?;
    first.description = Ok(Description::parse("Water bill for March.")?);
    let stored = harness.ingestor.ingest(first).await?;

    let mut dropped = upload("scan.pdf", b"%PDF-1.4 bill")?;
    dropped.origin = Origin::Inbox;
    dropped.description = Err(DescriptionError::Missing);
    let duplicate = harness.ingestor.ingest(dropped).await?;

    assert!(duplicate.duplicate);
    assert_eq!(
        description(&db, stored.document_id).await?.as_deref(),
        Some("Water bill for March.")
    );
    assert_eq!(
        harness.index.documents()[0].description.as_deref(),
        Some("Water bill for March.")
    );
    Ok(())
}

/// Files dropped in the inbox carry no description or amounts.
#[sqlx::test]
async fn inbox_drops_are_exempt_from_the_required_field_rules(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let mut dropped = upload("scan.pdf", b"%PDF-1.4 scan")?;
    dropped.origin = Origin::Inbox;
    dropped.description = Err(DescriptionError::Missing);
    dropped.metadata.doc_type = Some("statement".into());
    let ingested = harness.ingestor.ingest(dropped).await?;
    assert!(!ingested.duplicate);
    assert_eq!(count(&db, "documents").await?, 1);
    Ok(())
}

#[sqlx::test]
async fn storage_failures_fail_the_job(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    // Make the originals root a file so nothing can be written under it.
    let root = harness.originals.path().to_owned();
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::write(&root, b"not a directory").unwrap();

    let result = harness.ingestor.ingest(upload("a.pdf", b"%PDF-1.4")?).await;
    assert!(matches!(result, Err(IngestError::Storage(_))), "{result:?}");
    let jobs = jobs(&db).await?;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].0, "failed");
    assert!(
        jobs[0]
            .2
            .as_deref()
            .unwrap()
            .starts_with("cannot store the original")
    );
    assert_eq!(count(&db, "documents").await?, 0);
    std::fs::remove_file(&root).unwrap();
    Ok(())
}

#[sqlx::test]
async fn ingest_leaves_records_untouched(db: PgPool) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO records (kind, source, external_id, occurred_on, amount, currency)
         VALUES ('bill', 'utility-bot', 'inv-1', DATE '2026-03-31', 84.20, 'CAD')",
    )
    .execute(&db)
    .await
    .unwrap();
    let before: (i64, chrono::DateTime<chrono::Utc>, Option<i64>) =
        sqlx::query_as("SELECT id, updated_at, document_id FROM records")
            .fetch_one(&db)
            .await
            .unwrap();

    let harness = Harness::basic(&db)?;
    harness
        .ingestor
        .ingest(upload("bill.pdf", b"%PDF-1.4 bill")?)
        .await
        .unwrap();

    let after: (i64, chrono::DateTime<chrono::Utc>, Option<i64>) =
        sqlx::query_as("SELECT id, updated_at, document_id FROM records")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(before, after);
    assert_eq!(count(&db, "records").await?, 1);
    assert!(harness.index.records().is_empty());
    Ok(())
}

#[sqlx::test]
async fn reindex_rebuilds_documents_and_records_from_postgres(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let ingested = harness
        .ingestor
        .ingest(upload("a.pdf", b"%PDF-1.4 a")?)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO accounts (institution, name) VALUES ('Example Bank', 'Chequing');
         INSERT INTO records (kind, source, external_id, occurred_on, period_start, period_end,
                              amount, currency, account_id, counterparty)
         VALUES ('bill', 'utility-bot', 'inv-1', DATE '2026-03-31', DATE '2026-03-01',
                 DATE '2026-03-31', 84.2, 'CAD', 1, 'Example Utility')",
    )
    .execute(&db)
    .await
    .unwrap();

    let index = MemoryIndex::default();
    let stats = search::reindex(&db, &index).await.unwrap();
    assert_eq!((stats.documents, stats.records), (1, 1));
    assert_eq!(index.documents()[0].id, ingested.document_id);
    let record = &index.records()[0];
    assert_eq!(record.amount, Some(84.2));
    assert_eq!(record.account.as_deref(), Some("Example Bank / Chequing"));
    assert_eq!(record.period_start.as_deref(), Some("2026-03-01"));
    assert_eq!(record.occurred_on_ts, 1_774_915_200);

    // A failing index surfaces the error.
    assert!(search::reindex(&db, &MemoryIndex::failing()).await.is_err());
    Ok(())
}

struct NoOcr;
impl Ocr for NoOcr {
    fn recognize(&self, _: RgbImage) -> Result<String, OcrError> {
        Err(OcrError::NotConfigured)
    }
}

#[sqlx::test]
async fn anydoc_end_to_end(db: PgPool) -> anyhow::Result<()> {
    let extractor = Arc::new(LocalExtractor::new(NoOcr));
    let harness = Harness::new(&db, extractor, MemoryIndex::default())?;

    let text = pdf::with_pages(&[pdf::Page::Text("Statement period March 2026")]);
    let ingested = harness
        .ingestor
        .ingest(upload("statement.pdf", &text)?)
        .await
        .unwrap();
    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.extraction_method, "anydoc");
    assert!(
        row.markdown
            .unwrap()
            .contains("Statement period March 2026"),
        "anydoc output"
    );

    // A scan needs OCR, which has no models here: stored, but failed.
    let scan = pdf::with_pages(&[pdf::Page::Scan]);
    let ingested = harness
        .ingestor
        .ingest(upload("scan.pdf", &scan)?)
        .await
        .unwrap();
    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.extraction_status, "failed");
    assert_eq!(
        row.extraction_error.as_deref(),
        Some("OCR models not configured (set OCR_MODELS_DIR)")
    );
    Ok(())
}

#[sqlx::test]
async fn email_end_to_end(db: PgPool) -> anyhow::Result<()> {
    let extractor = Arc::new(LocalExtractor::new(NoOcr));
    let harness = Harness::new(&db, extractor, MemoryIndex::default())?;
    let eml = "Received: from mx.example.com by mail.example.com\r\n\
        From: Example Utility <billing@example.com>\r\n\
        To: sam@example.com\r\n\
        Subject: Your March bill\r\n\
        Date: Tue, 31 Mar 2026 08:00:00 -0400\r\n\
        \r\n\
        Amount due: 61.20\r\n";

    // Sniffed from the content, whatever the name.
    let ingested = harness
        .ingestor
        .ingest(upload("message", eml.as_bytes())?)
        .await
        .unwrap();
    let row = document(&db, ingested.document_id).await?;
    assert_eq!(row.mime, "message/rfc822");
    assert_eq!(row.extraction_method, "email");
    assert_eq!(row.extraction_status, "succeeded");
    let markdown = row.markdown.unwrap();
    assert!(markdown.starts_with("# Your March bill\n"), "{markdown}");
    assert!(markdown.contains("Amount due: 61.20"), "{markdown}");

    let hits = harness.index.documents();
    assert!(
        hits[0]
            .markdown
            .as_deref()
            .unwrap()
            .contains("billing@example.com")
    );
    Ok(())
}

/// Waits until `n` extractions are in progress, so concurrent ingests of
/// the same bytes all get past the duplicate check before any inserts.
struct RendezvousExtractor(std::sync::Barrier);

impl mission_control::extract::Extractor for RendezvousExtractor {
    fn extract(
        &self,
        bytes: &[u8],
        kind: mission_control::extract::FileKind,
    ) -> Result<mission_control::extract::Extracted, ExtractError> {
        self.0.wait();
        FakeExtractor(Ok(())).extract(bytes, kind)
    }
}

#[sqlx::test]
async fn concurrent_uploads_of_the_same_bytes_make_one_document(db: PgPool) -> anyhow::Result<()> {
    let extractor = Arc::new(RendezvousExtractor(std::sync::Barrier::new(2)));
    let harness = Harness::new(&db, extractor, MemoryIndex::default())?;
    let bytes = b"%PDF-1.4 raced";

    let (a, b) = tokio::join!(
        harness.ingestor.ingest(upload("a.pdf", bytes)?),
        harness.ingestor.ingest(upload("b.pdf", bytes)?),
    );
    let (a, b) = (a.unwrap(), b.unwrap());

    assert_eq!(a.document_id, b.document_id);
    assert_eq!([a.duplicate, b.duplicate].iter().filter(|d| **d).count(), 1);
    assert_eq!(count(&db, "documents").await?, 1);
    assert_eq!(harness.index.documents().len(), 1);
    Ok(())
}

/// Every file under the originals root, except the temp directory.
fn stored_files(root: &std::path::Path) -> anyhow::Result<Vec<std::path::PathBuf>> {
    let mut files = Vec::new();
    for shard in std::fs::read_dir(root)? {
        let shard = shard?.path();
        if shard.file_name().context("shard without a name")? == ".tmp" {
            continue;
        }
        for file in std::fs::read_dir(&shard)? {
            files.push(file?.path());
        }
    }
    Ok(files)
}

#[sqlx::test]
async fn same_bytes_under_another_extension_leave_no_orphan_original(
    db: PgPool,
) -> anyhow::Result<()> {
    let extractor = Arc::new(RendezvousExtractor(std::sync::Barrier::new(2)));
    let harness = Harness::new(&db, extractor, MemoryIndex::default())?;
    let bytes = b"%PDF-1.4 same bytes, two names";

    let (a, b) = tokio::join!(
        harness.ingestor.ingest(upload("scan.pdf", bytes)?),
        harness.ingestor.ingest(upload("scan.bin", bytes)?),
    );
    assert_eq!(a.unwrap().document_id, b.unwrap().document_id);

    let files = stored_files(harness.originals.path())?;
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(std::fs::read(&files[0]).unwrap(), bytes);
    Ok(())
}

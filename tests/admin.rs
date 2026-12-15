//! Admin-only document maintenance (host CLI `delete-document`), against a
//! real Postgres, a temp originals store and the in-memory index.

use mission_control::admin::{self, DeleteError};
use mission_control::documents;
use mission_control::ingest::{Metadata, ReextractError, Upload};
use mission_control::search::{self, MemoryIndex};
use sqlx::PgPool;
use test_support::Harness;

fn upload(filename: &str, bytes: &[u8]) -> anyhow::Result<Upload> {
    Ok(Upload {
        filename: filename.into(),
        bytes: bytes.to_vec(),
        description: Some(mission_control::description::Description::parse(
            "A test document.",
        )?),
        metadata: Metadata::default(),
        source: "test-bot".into(),
        extra: serde_json::Map::new(),
    })
}

async fn delete(
    harness: &Harness,
    db: &PgPool,
    id: i64,
    force: bool,
) -> Result<admin::Deletion, DeleteError> {
    admin::delete_document(
        db,
        harness.ingestor.store(),
        harness.index.as_ref(),
        id,
        force,
    )
    .await
}

#[sqlx::test]
async fn deleting_an_unknown_id_is_a_clear_error(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let err = delete(&harness, &db, 4242, false).await.unwrap_err();
    assert!(matches!(err, DeleteError::NotFound(4242)), "{err:?}");
    assert_eq!(err.to_string(), "no document with id 4242");
    Ok(())
}

async fn ingest(harness: &Harness, name: &str, bytes: &[u8]) -> anyhow::Result<i64> {
    Ok(harness
        .ingestor
        .ingest(upload(name, bytes)?)
        .await?
        .document_id)
}

#[sqlx::test]
async fn delete_removes_the_row_and_keeps_ingestion_history(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await?;

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert_eq!(deleted.id, id);

    assert!(documents::get(&db, id).await.unwrap().is_none());
    assert!(documents::get(&db, other).await.unwrap().is_some());
    let jobs: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT status, document_id FROM ingestion_jobs ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        jobs,
        [
            ("succeeded".into(), None),
            ("succeeded".into(), Some(other))
        ],
        "jobs stay as history, unlinked from the deleted document"
    );

    let again = delete(&harness, &db, id, false).await.unwrap_err();
    assert_eq!(again.to_string(), format!("no document with id {id}"));
    Ok(())
}

#[sqlx::test]
async fn delete_removes_the_search_entry(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await?;

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(deleted.problems.is_empty(), "{:?}", deleted.problems);

    let indexed: Vec<i64> = harness.index.documents().iter().map(|d| d.id).collect();
    assert_eq!(indexed, [other]);
    Ok(())
}

#[sqlx::test]
async fn an_index_failure_is_reported_after_the_row_is_gone(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::new(&db, test_support::ok_extractor(), MemoryIndex::failing())?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(documents::get(&db, id).await.unwrap().is_none());
    assert_eq!(deleted.problems.len(), 1, "{:?}", deleted.problems);
    assert!(
        deleted.problems[0].contains("reindex"),
        "{:?}",
        deleted.problems
    );
    Ok(())
}

#[sqlx::test]
async fn delete_removes_the_original_file(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    let path = harness.ingestor.store().path(&doc.file_ref).unwrap();
    assert!(path.is_file());

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(!path.exists(), "the original is removed");
    assert_eq!(deleted.original, admin::OriginalFile::Removed);
    Ok(())
}

#[sqlx::test]
async fn an_already_missing_original_is_fine(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    std::fs::remove_file(harness.ingestor.store().path(&doc.file_ref).unwrap()).unwrap();

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert_eq!(deleted.original, admin::OriginalFile::AlreadyMissing);
    assert!(deleted.problems.is_empty(), "{:?}", deleted.problems);
    assert!(documents::get(&db, id).await.unwrap().is_none());
    Ok(())
}

#[sqlx::test]
async fn a_file_ref_escaping_the_store_is_never_followed(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let outside =
        tempfile::NamedTempFile::new_in(harness.originals.path().parent().unwrap()).unwrap();
    let name = outside.path().file_name().unwrap().to_str().unwrap();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO documents (sha256, file_ref, mime, original_filename, size_bytes)
         VALUES (repeat('a', 64), $1, 'application/pdf', 'x.pdf', 1) RETURNING id",
    )
    .bind(format!("../{name}"))
    .fetch_one(&db)
    .await
    .unwrap();

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(
        outside.path().exists(),
        "a file outside the store is untouched"
    );
    assert_eq!(deleted.original, admin::OriginalFile::Kept);
    assert!(
        deleted
            .problems
            .iter()
            .any(|p| p.contains("invalid file reference")),
        "{:?}",
        deleted.problems
    );
    Ok(())
}

async fn link_record(db: &PgPool, document_id: i64, external_id: &str) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "INSERT INTO records (kind, source, external_id, occurred_on, document_id)
         VALUES ('bill', 'test-bot', $1, '2026-01-31', $2) RETURNING id",
    )
    .bind(external_id)
    .bind(document_id)
    .fetch_one(db)
    .await?)
}

#[sqlx::test]
async fn linked_records_block_the_delete_without_force(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    link_record(&db, id, "bill-1").await?;
    link_record(&db, id, "bill-2").await?;

    let err = delete(&harness, &db, id, false).await.unwrap_err();
    assert!(
        matches!(err, DeleteError::LinkedRecords { id: i, count: 2 } if i == id),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!("document {id} is linked to 2 record(s); use --force to delete it and unlink them")
    );

    let doc = documents::get(&db, id).await.unwrap();
    assert!(doc.is_some(), "nothing is deleted");
    let path = harness
        .ingestor
        .store()
        .path(&doc.unwrap().file_ref)
        .unwrap();
    assert!(path.is_file());
    assert_eq!(harness.index.documents().len(), 1);
    Ok(())
}

#[sqlx::test]
async fn force_deletes_and_unlinks_the_records(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await?;
    let linked = link_record(&db, id, "bill-1").await?;
    let unrelated = link_record(&db, other, "bill-2").await?;
    search::index_records(&db, harness.index.as_ref(), &[linked, unrelated])
        .await
        .unwrap();

    let deleted = delete(&harness, &db, id, true).await.unwrap();
    assert_eq!(deleted.unlinked_records, 1);
    assert!(deleted.problems.is_empty(), "{:?}", deleted.problems);
    assert!(documents::get(&db, id).await.unwrap().is_none());

    let rows: Vec<(i64, Option<i64>)> =
        sqlx::query_as("SELECT id, document_id FROM records ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows, [(linked, None), (unrelated, Some(other))]);
    let indexed: Vec<(i64, Option<i64>)> = harness
        .index
        .records()
        .iter()
        .map(|r| (r.id, r.document_id))
        .collect();
    assert_eq!(indexed, rows, "the records index follows");
    Ok(())
}

/// Deleting (and re-extracting) is for the operator on the host only: no
/// HTTP route, UI route or bot token can do it.
#[sqlx::test]
async fn no_http_route_deletes_documents(db: PgPool) -> anyhow::Result<()> {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use tower::ServiceExt;

    let harness = Harness::basic(&db)?;
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await?;
    let token = mission_control::tokens::create(
        &db,
        "writer",
        &[
            mission_control::tokens::Scope::Read,
            mission_control::tokens::Scope::Write,
        ],
    )
    .await
    .unwrap();
    let app = mission_control::http::router(harness.state(&db, 4096));
    let attempts = [
        (Method::DELETE, format!("/api/documents/{id}")),
        (Method::DELETE, format!("/api/documents/{id}/original")),
        (Method::DELETE, format!("/documents/{id}")),
        (Method::DELETE, format!("/documents/{id}/file")),
        (Method::POST, format!("/api/documents/{id}/delete")),
        (Method::POST, format!("/documents/{id}/delete")),
        (Method::POST, format!("/api/documents/{id}/reextract")),
        (Method::POST, format!("/documents/{id}/reextract")),
    ];
    for (method, uri) in attempts {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(&uri)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            matches!(
                response.status(),
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{method} {uri}: {}",
            response.status()
        );
    }
    assert!(documents::get(&db, id).await.unwrap().is_some());
    Ok(())
}

// --- reextract -------------------------------------------------------------

#[sqlx::test]
async fn reextracting_an_unknown_id_is_a_clear_error(db: PgPool) -> anyhow::Result<()> {
    let harness = Harness::basic(&db)?;
    let err = harness.ingestor.reextract(4242).await.unwrap_err();
    assert!(matches!(err, ReextractError::NotFound(4242)), "{err:?}");
    assert_eq!(err.to_string(), "no document with id 4242");
    Ok(())
}

const EML: &str = "From: Example Utility <billing@example.com>\r\n\
    To: sam@example.com\r\n\
    Subject: Your March bill\r\n\
    Date: Tue, 31 Mar 2026 08:00:00 -0400\r\n\
    \r\n\
    Amount due: 61.20\r\n";

/// A harness with the real extractor (no OCR models).
fn real_extraction(db: &PgPool, index: MemoryIndex) -> anyhow::Result<Harness> {
    Harness::new(db, test_support::local_extractor(), index)
}

/// Ingest `EML` with metadata, then make it look like it was stored before
/// email support: unknown type, unsupported, no text.
async fn legacy_email(harness: &Harness, db: &PgPool) -> anyhow::Result<i64> {
    let id = harness
        .ingestor
        .ingest(Upload {
            metadata: Metadata {
                title: Some("March bill".into()),
                correspondent: Some("Example Utility".into()),
                tags: vec!["bills".into()],
                ..Metadata::default()
            },
            ..upload("bill.eml", EML.as_bytes())?
        })
        .await?
        .document_id;
    sqlx::query(
        "UPDATE documents SET mime = 'application/octet-stream', markdown = NULL,
             extraction_method = 'none', extraction_status = 'unsupported',
             extraction_error = 'unsupported: not a recognized document or image format'
         WHERE id = $1",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(id)
}

#[sqlx::test]
async fn reextract_redetects_the_type_and_keeps_the_metadata(db: PgPool) -> anyhow::Result<()> {
    let harness = real_extraction(&db, MemoryIndex::default())?;
    let id = legacy_email(&harness, &db).await?;

    let done = harness.ingestor.reextract(id).await.unwrap();
    assert_eq!(done.mime, "message/rfc822");
    assert_eq!(done.extraction_status, "succeeded");
    assert_eq!(done.index_problem, None);

    let doc = documents::get(&db, id).await.unwrap().unwrap();
    assert_eq!(doc.mime, "message/rfc822");
    assert_eq!(doc.extraction_method, "email");
    assert_eq!(doc.extraction_status, "succeeded");
    assert_eq!(doc.extraction_error, None);
    assert!(
        doc.markdown
            .as_deref()
            .unwrap()
            .contains("Amount due: 61.20"),
        "{:?}",
        doc.markdown
    );
    assert_eq!(doc.title.as_deref(), Some("March bill"));
    assert_eq!(doc.correspondent.as_deref(), Some("Example Utility"));
    assert_eq!(doc.tags, ["bills"]);
    assert_eq!(doc.original_filename, "bill.eml");

    let indexed = harness.index.documents();
    assert_eq!(indexed[0].mime, "message/rfc822");
    assert!(indexed[0].markdown.as_deref().unwrap().contains("61.20"));
    Ok(())
}

#[sqlx::test]
async fn reextract_without_the_original_is_a_clear_error(db: PgPool) -> anyhow::Result<()> {
    let harness = real_extraction(&db, MemoryIndex::default())?;
    let id = legacy_email(&harness, &db).await?;
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    std::fs::remove_file(harness.ingestor.store().path(&doc.file_ref).unwrap()).unwrap();

    let err = harness.ingestor.reextract(id).await.unwrap_err();
    assert!(
        matches!(err, ReextractError::OriginalMissing { .. }),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!(
            "the original of document {id} is missing from ORIGINALS_DIR ({})",
            doc.file_ref
        )
    );
    let unchanged = documents::get(&db, id).await.unwrap().unwrap();
    assert_eq!(unchanged.extraction_status, "unsupported");
    Ok(())
}

#[sqlx::test]
async fn reextract_reports_an_index_failure(db: PgPool) -> anyhow::Result<()> {
    let harness = real_extraction(&db, MemoryIndex::failing())?;
    let id = legacy_email(&harness, &db).await?;

    let done = harness.ingestor.reextract(id).await.unwrap();
    assert!(done.index_problem.is_some());
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    assert_eq!(doc.extraction_method, "email", "Postgres is updated anyway");
    Ok(())
}

#[sqlx::test]
async fn reextract_keeps_the_description_in_postgres_and_the_index(
    db: PgPool,
) -> anyhow::Result<()> {
    let harness = real_extraction(&db, MemoryIndex::default())?;
    let id = harness
        .ingestor
        .ingest(Upload {
            description: Some(
                mission_control::description::Description::parse(
                    "  March utility bill sent by email.  ",
                )
                .unwrap(),
            ),
            ..upload("bill.eml", EML.as_bytes())?
        })
        .await
        .unwrap()
        .document_id;

    harness.ingestor.reextract(id).await.unwrap();

    let doc = documents::get(&db, id).await.unwrap().unwrap();
    assert_eq!(
        doc.description.as_deref(),
        Some("March utility bill sent by email.")
    );
    let indexed = harness.index.documents();
    assert_eq!(indexed.len(), 1);
    assert_eq!(
        indexed[0].description.as_deref(),
        Some("March utility bill sent by email.")
    );
    Ok(())
}

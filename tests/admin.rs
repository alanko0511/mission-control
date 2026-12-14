//! Admin-only document maintenance (host CLI `delete-document`), against a
//! real Postgres, a temp originals store and the in-memory index.

mod common;

use common::Harness;
use mission_control::admin::{self, DeleteError};
use mission_control::documents;
use mission_control::ingest::{Metadata, Upload};
use mission_control::search::{self, MemoryIndex};
use sqlx::PgPool;

fn upload(filename: &str, bytes: &[u8]) -> Upload {
    Upload {
        filename: filename.into(),
        bytes: bytes.to_vec(),
        metadata: Metadata::default(),
        source: "test-bot".into(),
        extra: serde_json::Map::new(),
    }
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
async fn deleting_an_unknown_id_is_a_clear_error(db: PgPool) {
    let harness = Harness::basic(&db);
    let err = delete(&harness, &db, 4242, false).await.unwrap_err();
    assert!(matches!(err, DeleteError::NotFound(4242)), "{err:?}");
    assert_eq!(err.to_string(), "no document with id 4242");
}

async fn ingest(harness: &Harness, name: &str, bytes: &[u8]) -> i64 {
    harness
        .ingestor
        .ingest(upload(name, bytes))
        .await
        .unwrap()
        .document_id
}

#[sqlx::test]
async fn delete_removes_the_row_and_keeps_ingestion_history(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await;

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
}

#[sqlx::test]
async fn delete_removes_the_search_entry(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await;

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(deleted.problems.is_empty(), "{:?}", deleted.problems);

    let indexed: Vec<i64> = harness.index.documents().iter().map(|d| d.id).collect();
    assert_eq!(indexed, [other]);
}

#[sqlx::test]
async fn an_index_failure_is_reported_after_the_row_is_gone(db: PgPool) {
    let harness = Harness::new(&db, common::ok_extractor(), MemoryIndex::failing());
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(documents::get(&db, id).await.unwrap().is_none());
    assert_eq!(deleted.problems.len(), 1, "{:?}", deleted.problems);
    assert!(
        deleted.problems[0].contains("reindex"),
        "{:?}",
        deleted.problems
    );
}

#[sqlx::test]
async fn delete_removes_the_original_file(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    let path = harness.ingestor.store().path(&doc.file_ref).unwrap();
    assert!(path.is_file());

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert!(!path.exists(), "the original is removed");
    assert_eq!(deleted.original, admin::OriginalFile::Removed);
}

#[sqlx::test]
async fn an_already_missing_original_is_fine(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    let doc = documents::get(&db, id).await.unwrap().unwrap();
    std::fs::remove_file(harness.ingestor.store().path(&doc.file_ref).unwrap()).unwrap();

    let deleted = delete(&harness, &db, id, false).await.unwrap();
    assert_eq!(deleted.original, admin::OriginalFile::AlreadyMissing);
    assert!(deleted.problems.is_empty(), "{:?}", deleted.problems);
    assert!(documents::get(&db, id).await.unwrap().is_none());
}

#[sqlx::test]
async fn a_file_ref_escaping_the_store_is_never_followed(db: PgPool) {
    let harness = Harness::basic(&db);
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
}

async fn link_record(db: &PgPool, document_id: i64, external_id: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO records (kind, source, external_id, occurred_on, document_id)
         VALUES ('bill', 'test-bot', $1, '2026-01-31', $2) RETURNING id",
    )
    .bind(external_id)
    .bind(document_id)
    .fetch_one(db)
    .await
    .unwrap()
}

#[sqlx::test]
async fn linked_records_block_the_delete_without_force(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    link_record(&db, id, "bill-1").await;
    link_record(&db, id, "bill-2").await;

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
}

#[sqlx::test]
async fn force_deletes_and_unlinks_the_records(db: PgPool) {
    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
    let other = ingest(&harness, "other.pdf", b"%PDF-1.4 other").await;
    let linked = link_record(&db, id, "bill-1").await;
    let unrelated = link_record(&db, other, "bill-2").await;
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
}

/// Deleting (and re-extracting) is for the operator on the host only: no
/// HTTP route, UI route or bot token can do it.
#[sqlx::test]
async fn no_http_route_deletes_documents(db: PgPool) {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode, header};
    use tower::ServiceExt;

    let harness = Harness::basic(&db);
    let id = ingest(&harness, "bill.pdf", b"%PDF-1.4 bill").await;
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
}

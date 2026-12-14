//! The inbox watcher against a real Postgres and a temp directory.

mod common;

use std::fs;

use common::Harness;
use mission_control::documents::{self, ListFilter};
use mission_control::inbox::{FAILED, Inbox, PROCESSED, ScanStats};
use sqlx::PgPool;

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[sqlx::test]
async fn settled_files_are_ingested_and_moved(db: PgPool) {
    let harness = Harness::basic(&db);
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(dir.path(), harness.ingestor.clone(), 1024);

    fs::write(dir.path().join("bill.pdf"), b"%PDF-1.4 inbox bill").unwrap();
    fs::write(dir.path().join("copy of bill.pdf"), b"%PDF-1.4 inbox bill").unwrap();
    fs::write(dir.path().join("empty.pdf"), b"").unwrap();
    fs::write(dir.path().join("huge.pdf"), vec![b'x'; 2048]).unwrap();
    fs::write(dir.path().join(".partial.pdf"), b"%PDF still copying").unwrap();

    // First sight: everything waits one scan to make sure it is complete.
    let first = inbox.scan().await.unwrap();
    assert_eq!(
        first,
        ScanStats {
            processed: 0,
            failed: 0,
            waiting: 4
        }
    );

    let second = inbox.scan().await.unwrap();
    assert_eq!(
        second,
        ScanStats {
            processed: 2,
            failed: 2,
            waiting: 0
        }
    );

    assert_eq!(names(dir.path()), [".partial.pdf", FAILED, PROCESSED]);
    assert_eq!(
        names(&dir.path().join(PROCESSED)),
        ["bill.pdf", "copy of bill.pdf"]
    );
    assert_eq!(
        names(&dir.path().join(FAILED)),
        [
            "empty.pdf",
            "empty.pdf.error.txt",
            "huge.pdf",
            "huge.pdf.error.txt"
        ]
    );
    let reason = fs::read_to_string(dir.path().join(FAILED).join("empty.pdf.error.txt")).unwrap();
    assert_eq!(reason, "the file is empty\n");

    // The two copies are one document, from the inbox source.
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT original_filename, source FROM documents")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.as_deref(), Some("inbox"));
}

#[sqlx::test]
async fn changing_files_wait_and_name_clashes_are_kept(db: PgPool) {
    let harness = Harness::basic(&db);
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(dir.path(), harness.ingestor.clone(), 1024);
    let file = dir.path().join("scan.pdf");

    fs::write(&file, b"%PDF-1.4 part").unwrap();
    inbox.scan().await.unwrap();
    fs::write(&file, b"%PDF-1.4 part and the rest").unwrap();
    assert_eq!(inbox.scan().await.unwrap().waiting, 1, "size changed: wait");
    assert_eq!(inbox.scan().await.unwrap().processed, 1);

    // A second, different file with the same name does not overwrite the first.
    fs::write(&file, b"%PDF-1.4 another scan").unwrap();
    inbox.scan().await.unwrap();
    assert_eq!(inbox.scan().await.unwrap().processed, 1);
    let processed = names(&dir.path().join(PROCESSED));
    assert_eq!(processed.len(), 2);
    assert!(processed.contains(&"scan.pdf".to_owned()));
    assert!(
        processed.iter().any(|name| name.ends_with("-scan.pdf")),
        "{processed:?}"
    );
}

#[sqlx::test]
async fn inbox_documents_have_no_description_until_one_is_set(db: PgPool) {
    let harness = Harness::basic(&db);
    let dir = tempfile::tempdir().unwrap();
    let mut inbox = Inbox::new(dir.path(), harness.ingestor.clone(), 1024);
    fs::write(dir.path().join("scan.pdf"), b"%PDF-1.4 scanned letter").unwrap();
    inbox.scan().await.unwrap();
    inbox.scan().await.unwrap();

    let found = documents::list(&db, &ListFilter::default(), 10, 0)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    // No placeholder text: a bot or the operator adds one later.
    assert_eq!(found[0].description, None);
}

//! Host-only document maintenance, run from the CLI by the operator. Never
//! exposed over HTTP, MCP or bot tokens.

use sqlx::PgPool;

use crate::originals::OriginalsStore;
use crate::search::{self, SearchIndex};

/// What [`delete_document`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    pub id: i64,
    /// Records that linked to the document and now have no document
    /// (only with `force`).
    pub unlinked_records: usize,
    /// Cleanup steps that failed after the row was deleted (the deletion
    /// itself stands). Empty when everything was removed.
    pub problems: Vec<String>,
    pub original: OriginalFile,
}

/// What happened to the stored original of a deleted document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginalFile {
    Removed,
    /// It was not there any more; nothing to do.
    AlreadyMissing,
    /// Removing it failed (see [`Deletion::problems`]); it is now an orphan.
    Kept,
}

#[derive(Debug, thiserror::Error)]
pub enum DeleteError {
    #[error("no document with id {0}")]
    NotFound(i64),
    #[error(
        "document {id} is linked to {count} record(s); use --force to delete it and unlink them"
    )]
    LinkedRecords { id: i64, count: i64 },
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Delete document `id`: its row, its search entry and its stored original.
///
/// Order, so a failure never leaves a row pointing at a missing file:
/// 1. One transaction locks the row (`FOR UPDATE`, which also blocks new
///    record links until it ends), counts the linked records and refuses
///    unless `force`; with `force` it unlinks them (`document_id = NULL`).
///    Then it deletes the row; `ingestion_jobs` keep their history with
///    `document_id = NULL` (the foreign key's `ON DELETE SET NULL`).
/// 2. After the commit: remove the search entry and refresh the unlinked
///    records' entries, then remove the original file (an already-missing
///    file is fine; refs that would escape the store are refused).
///
/// Step 2 failures do not undo step 1: they are returned in
/// [`Deletion::problems`]. `reindex` repairs the index; a file left behind
/// is an orphan nothing points to.
pub async fn delete_document(
    db: &PgPool,
    store: &OriginalsStore,
    search: &dyn SearchIndex,
    id: i64,
    force: bool,
) -> Result<Deletion, DeleteError> {
    let mut tx = db.begin().await?;
    let found: Option<String> =
        sqlx::query_scalar("SELECT file_ref FROM documents WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(file_ref) = found else {
        return Err(DeleteError::NotFound(id));
    };
    // The row lock above blocks new links: inserting or updating a record
    // that references this document waits for it (foreign-key check).
    let linked: i64 = sqlx::query_scalar("SELECT count(*) FROM records WHERE document_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if linked > 0 && !force {
        return Err(DeleteError::LinkedRecords { id, count: linked });
    }
    // ON DELETE SET NULL would unlink them too; doing it here returns the
    // ids, so their search entries can be refreshed.
    let unlinked: Vec<i64> = sqlx::query_scalar(
        "UPDATE records SET document_id = NULL WHERE document_id = $1 RETURNING id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM documents WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let mut problems = Vec::new();
    if let Err(e) = search.delete_document(id).await {
        problems.push(format!("{e} (run `reindex` to rebuild the index)"));
    }
    if let Err(e) = search::index_records(db, search, &unlinked).await {
        problems.push(format!(
            "cannot refresh the unlinked records in the index: {e} (run `reindex`)"
        ));
    }
    let original = match store.remove(&file_ref).await {
        Ok(true) => OriginalFile::Removed,
        Ok(false) => {
            tracing::info!(document_id = id, %file_ref, "original was already missing");
            OriginalFile::AlreadyMissing
        }
        Err(e) => {
            problems.push(format!("cannot remove the original {file_ref:?}: {e}"));
            OriginalFile::Kept
        }
    };
    Ok(Deletion {
        id,
        unlinked_records: unlinked.len(),
        problems,
        original,
    })
}

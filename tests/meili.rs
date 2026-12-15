//! Against a real Meilisearch. Ignored by default; run with
//! `MEILI_URL=http://127.0.0.1:7700 [MEILI_MASTER_KEY=...] cargo test --test meili -- --ignored`.
//! Uses randomly prefixed indexes and deletes them afterwards.

use meilisearch_sdk::client::Client;
use mission_control::description::Description;
use mission_control::ingest::{Amount, Metadata, Origin, Upload};
use mission_control::search::{
    self, DocumentEntry, Meili, MemoryIndex, SearchIndex, SearchRequest,
};
use sqlx::PgPool;
use test_support::{Harness, ok_extractor};

#[sqlx::test]
#[ignore = "needs a Meilisearch server (MEILI_URL)"]
async fn reindex_into_meilisearch_and_filter(db: PgPool) -> anyhow::Result<()> {
    let url = std::env::var("MEILI_URL").expect("MEILI_URL must be set for this test");
    let key = std::env::var("MEILI_MASTER_KEY").ok();
    let prefix = format!("test_{}_", &mission_control::tokens::generate()?[3..15]);
    let meili = Meili::new(&url, key.as_deref())
        .unwrap()
        .with_index_prefix(&prefix);

    let harness = Harness::new(&db, ok_extractor(), MemoryIndex::default())?;
    for (name, doc_type) in [("a.pdf", "bill"), ("b.pdf", "statement")] {
        harness
            .ingestor
            .ingest(Upload {
                filename: name.into(),
                bytes: format!("%PDF-1.4 {name}").into_bytes(),
                description: Ok(Description::parse("A test document.").unwrap()),
                metadata: Metadata {
                    doc_type: Some(doc_type.into()),
                    // Satisfies both: a bill's amount, a statement's closing balance.
                    amounts: vec![Amount {
                        label: Some("balance".into()),
                        amount: "10.00".into(),
                        currency: Some("CAD".into()),
                    }],
                    ..Metadata::default()
                },
                origin: Origin::Client,
                source: "test-bot".into(),
                extra: serde_json::Map::new(),
            })
            .await
            .unwrap();
    }

    let stats = search::reindex(&db, &meili).await.unwrap();
    assert_eq!(stats.documents, 2);

    let client = Client::new(&url, key.as_deref()).unwrap();
    let index = client.index(format!("{prefix}documents"));
    let hits = index
        .search()
        .with_query("extracted")
        .with_filter("doc_type = bill")
        .execute::<DocumentEntry>()
        .await
        .unwrap()
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].result.original_filename, "a.pdf");

    // The same through SearchIndex::search, with a snippet.
    let found = meili
        .search(&SearchRequest {
            r#type: Some("bill".into()),
            ..SearchRequest::new("extracted")
        })
        .await
        .unwrap();
    assert_eq!(found.documents.len(), 1);
    assert_eq!(found.documents[0].original_filename, "a.pdf");
    assert!(found.documents[0].snippet.is_some());
    assert!(found.records.is_empty());

    // Deleting one entry (twice: a missing entry is fine) leaves the other.
    let deleted = found.documents[0].id;
    meili.delete_document(deleted).await.unwrap();
    meili.delete_document(deleted).await.unwrap();
    let left = meili
        .search(&SearchRequest::new("extracted"))
        .await
        .unwrap();
    assert_eq!(left.documents.len(), 1);
    assert_eq!(left.documents[0].original_filename, "b.pdf");

    for uid in ["documents", "records"] {
        let _ = client.index(format!("{prefix}{uid}")).delete().await;
    }
    Ok(())
}

#[sqlx::test]
#[ignore = "needs a Meilisearch server (MEILI_URL)"]
async fn configure_makes_descriptions_searchable_in_an_existing_index(
    db: PgPool,
) -> anyhow::Result<()> {
    let url = std::env::var("MEILI_URL").expect("MEILI_URL must be set for this test");
    let key = std::env::var("MEILI_MASTER_KEY").ok();
    let prefix = format!("test_{}_", &mission_control::tokens::generate()?[3..15]);
    let meili = Meili::new(&url, key.as_deref())
        .unwrap()
        .with_index_prefix(&prefix);
    let client = Client::new(&url, key.as_deref()).unwrap();
    let uid = format!("{prefix}documents");

    // An index created by an older release: description is not searchable.
    client
        .create_index(&uid, Some("id"))
        .await
        .unwrap()
        .wait_for_completion(&client, None, None)
        .await
        .unwrap();
    client
        .index(&uid)
        .set_searchable_attributes(["title", "original_filename", "markdown"])
        .await
        .unwrap()
        .wait_for_completion(&client, None, None)
        .await
        .unwrap();

    let harness = Harness::new(&db, ok_extractor(), MemoryIndex::default())?;
    harness
        .ingestor
        .ingest(Upload {
            filename: "scan-0001.pdf".into(),
            bytes: b"%PDF-1.4 scan".to_vec(),
            description: Ok(Description::parse(
                "Quarterly property tax notice from the municipality.",
            )
            .unwrap()),
            metadata: Metadata::default(),
            origin: Origin::Client,
            source: "test-bot".into(),
            extra: serde_json::Map::new(),
        })
        .await
        .unwrap();
    // What a running server does on startup and `reindex` does first.
    let stats = search::reindex(&db, &meili).await.unwrap();
    assert_eq!(stats.documents, 1);

    let found = meili
        .search(&SearchRequest::new("municipality"))
        .await
        .unwrap();
    assert_eq!(found.documents.len(), 1, "{found:?}");
    assert_eq!(
        found.documents[0].description.as_deref(),
        Some("Quarterly property tax notice from the municipality.")
    );

    for uid in ["documents", "records"] {
        let _ = client.index(format!("{prefix}{uid}")).delete().await;
    }
    Ok(())
}

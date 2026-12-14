//! In-memory [`SearchIndex`], for tests and for running without Meilisearch.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;

use super::{DocumentEntry, RecordEntry, SearchError, SearchIndex};

#[derive(Default)]
pub struct MemoryIndex {
    documents: Mutex<BTreeMap<i64, DocumentEntry>>,
    records: Mutex<BTreeMap<i64, RecordEntry>>,
    failing: bool,
}

impl MemoryIndex {
    /// An index whose writes all fail and that reports itself unhealthy.
    pub fn failing() -> Self {
        Self {
            failing: true,
            ..Self::default()
        }
    }

    pub fn documents(&self) -> Vec<DocumentEntry> {
        self.documents.lock().unwrap().values().cloned().collect()
    }

    pub fn records(&self) -> Vec<RecordEntry> {
        self.records.lock().unwrap().values().cloned().collect()
    }

    fn check(&self) -> Result<(), SearchError> {
        if self.failing {
            Err(SearchError("unavailable (failing test index)".into()))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
impl SearchIndex for MemoryIndex {
    async fn is_healthy(&self) -> bool {
        !self.failing
    }

    async fn configure(&self) -> Result<(), SearchError> {
        self.check()
    }

    async fn upsert_documents(&self, entries: &[DocumentEntry]) -> Result<(), SearchError> {
        self.check()?;
        let mut documents = self.documents.lock().unwrap();
        for entry in entries {
            documents.insert(entry.id, entry.clone());
        }
        Ok(())
    }

    async fn upsert_records(&self, entries: &[RecordEntry]) -> Result<(), SearchError> {
        self.check()?;
        let mut records = self.records.lock().unwrap();
        for entry in entries {
            records.insert(entry.id, entry.clone());
        }
        Ok(())
    }

    async fn clear(&self) -> Result<(), SearchError> {
        self.check()?;
        self.documents.lock().unwrap().clear();
        self.records.lock().unwrap().clear();
        Ok(())
    }
}

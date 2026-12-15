//! In-memory [`SearchIndex`], for tests and for running without Meilisearch.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;

use chrono::NaiveDate;

use super::{
    DocumentEntry, DocumentHit, RecordEntry, SearchError, SearchIndex, SearchRequest, SearchResults,
};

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
        lock(&self.documents).values().cloned().collect()
    }

    pub fn records(&self) -> Vec<RecordEntry> {
        lock(&self.records).values().cloned().collect()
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
        let mut documents = lock(&self.documents);
        for entry in entries {
            documents.insert(entry.id, entry.clone());
        }
        Ok(())
    }

    async fn upsert_records(&self, entries: &[RecordEntry]) -> Result<(), SearchError> {
        self.check()?;
        let mut records = lock(&self.records);
        for entry in entries {
            records.insert(entry.id, entry.clone());
        }
        Ok(())
    }

    async fn delete_document(&self, id: i64) -> Result<(), SearchError> {
        self.check()?;
        lock(&self.documents).remove(&id);
        Ok(())
    }

    /// Every query word must appear (case-insensitively) in the searchable
    /// fields; filters behave like the Meilisearch ones.
    async fn search(&self, request: &SearchRequest) -> Result<SearchResults, SearchError> {
        self.check()?;
        let words: Vec<String> = request
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let matches = |text: String| {
            let text = text.to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        };
        let mut results = SearchResults::default();
        if request.searches_documents() {
            results.documents = self
                .documents()
                .into_iter()
                .filter(|d| {
                    let text = [
                        d.title.clone(),
                        d.description.clone(),
                        d.correspondent.clone(),
                        d.doc_type.clone(),
                        Some(d.tags.join(" ")),
                        Some(d.original_filename.clone()),
                        d.markdown.clone(),
                    ];
                    matches(text.into_iter().flatten().collect::<Vec<_>>().join(" "))
                        && equal(&request.correspondent, d.correspondent.as_deref())
                        && equal(&request.owner, d.owner.as_deref())
                        && passes(
                            request,
                            d.doc_type.as_deref(),
                            d.source.as_deref(),
                            d.doc_date.as_deref(),
                            &d.amount_values,
                        )
                })
                .take(request.limit)
                .map(|d| DocumentHit::from_entry(d, None))
                .collect();
        }
        if request.searches_records() {
            results.records = self
                .records()
                .into_iter()
                .filter(|r| {
                    let text = [
                        r.description.clone(),
                        r.counterparty.clone(),
                        r.account.clone(),
                        Some(r.kind.clone()),
                        Some(r.source.clone()),
                        Some(r.external_id.clone()),
                    ];
                    matches(text.into_iter().flatten().collect::<Vec<_>>().join(" "))
                        && passes(
                            request,
                            Some(&r.kind),
                            Some(&r.source),
                            Some(&r.occurred_on),
                            &r.amount.into_iter().collect::<Vec<_>>(),
                        )
                })
                .take(request.limit)
                .collect();
        }
        Ok(results)
    }

    async fn clear(&self) -> Result<(), SearchError> {
        self.check()?;
        lock(&self.documents).clear();
        lock(&self.records).clear();
        Ok(())
    }
}

/// Lock `mutex`, recovering the data if a panicking thread poisoned it.
/// Acceptable here: this index only serves tests and local runs without
/// Meilisearch, every operation leaves the map consistent, and Postgres
/// stays the source of truth (`reindex` rebuilds any index).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn passes(
    request: &SearchRequest,
    r#type: Option<&str>,
    source: Option<&str>,
    date: Option<&str>,
    amounts: &[f64],
) -> bool {
    let date: Option<NaiveDate> = date.and_then(|d| d.parse().ok());
    let in_dates = |bound: Option<NaiveDate>, ok: fn(NaiveDate, NaiveDate) -> bool| {
        bound.is_none_or(|b| date.is_some_and(|d| ok(d, b)))
    };
    let in_amounts = amounts.iter().any(|a| {
        request.amount_min.is_none_or(|min| *a >= min)
            && request.amount_max.is_none_or(|max| *a <= max)
    }) || (request.amount_min.is_none() && request.amount_max.is_none());
    equal(&request.r#type, r#type)
        && equal(&request.source, source)
        && in_dates(request.date_from, |d, b| d >= b)
        && in_dates(request.date_to, |d, b| d <= b)
        && in_amounts
}

/// An unset filter matches everything.
fn equal(wanted: &Option<String>, actual: Option<&str>) -> bool {
    wanted.as_deref().is_none_or(|w| actual == Some(w))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Panic on another thread while holding `mutex`, leaving it poisoned.
    fn poison<T: Send>(mutex: &Mutex<T>) {
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _guard = mutex.lock();
                    panic!("poisoning the lock on purpose");
                })
                .join();
        });
        assert!(mutex.is_poisoned());
    }

    #[tokio::test]
    async fn a_poisoned_lock_does_not_break_later_operations() {
        let index = MemoryIndex::default();
        poison(&index.documents);
        poison(&index.records);

        assert!(index.documents().is_empty());
        assert!(index.records().is_empty());
        index.upsert_documents(&[]).await.unwrap();
        index.upsert_records(&[]).await.unwrap();
        index.delete_document(1).await.unwrap();
        index.clear().await.unwrap();
    }
}

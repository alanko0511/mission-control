//! Optional watched inbox directory (`INBOX_DIR`), polled on an interval.
//!
//! A file is ingested once it looks finished: unchanged size and mtime
//! across two consecutive scans, so a file still being copied in is left
//! alone. Afterwards it moves to `processed/` (also for duplicates and
//! documents whose extraction failed) or, if ingestion itself failed, to
//! `failed/` next to a `<name>.error.txt` with the reason. Hidden files
//! (`.name`) and directories are ignored.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::description::DescriptionError;
use crate::ingest::{Ingestor, Metadata, Origin, Upload};

pub const PROCESSED: &str = "processed";
pub const FAILED: &str = "failed";
pub const SOURCE: &str = "inbox";

pub struct Inbox {
    dir: PathBuf,
    ingestor: Arc<Ingestor>,
    max_bytes: usize,
    /// Size and mtime of each candidate at the previous scan.
    seen: HashMap<PathBuf, (u64, SystemTime)>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ScanStats {
    pub processed: usize,
    pub failed: usize,
    /// Files seen for the first time or still changing.
    pub waiting: usize,
}

impl Inbox {
    pub fn new(dir: impl Into<PathBuf>, ingestor: Arc<Ingestor>, max_bytes: usize) -> Self {
        Self {
            dir: dir.into(),
            ingestor,
            max_bytes,
            seen: HashMap::new(),
        }
    }

    /// Scan forever, every `interval`. Errors are logged, never fatal.
    pub async fn run(mut self, interval: Duration) {
        tracing::info!(dir = %self.dir.display(), ?interval, "watching inbox");
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            match self.scan().await {
                Ok(stats) if stats.processed + stats.failed > 0 => {
                    tracing::info!(?stats, "inbox scan");
                }
                Ok(_) => {}
                Err(e) => tracing::error!(dir = %self.dir.display(), "inbox scan failed: {e}"),
            }
        }
    }

    /// One pass over the inbox.
    pub async fn scan(&mut self) -> io::Result<ScanStats> {
        tokio::fs::create_dir_all(self.dir.join(PROCESSED)).await?;
        tokio::fs::create_dir_all(self.dir.join(FAILED)).await?;

        let mut stats = ScanStats::default();
        let mut current = HashMap::new();
        let mut entries = tokio::fs::read_dir(&self.dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let hidden = entry.file_name().to_string_lossy().starts_with('.');
            let meta = entry.metadata().await?;
            if hidden || !meta.is_file() {
                continue;
            }
            let state = (meta.len(), meta.modified()?);
            if self.seen.get(&path) == Some(&state) {
                match self.ingest(&path, meta.len()).await {
                    Ok(()) => stats.processed += 1,
                    Err(reason) => {
                        tracing::warn!(file = %path.display(), "inbox file failed: {reason}");
                        self.move_to(&path, FAILED, Some(&reason)).await?;
                        stats.failed += 1;
                    }
                }
            } else {
                current.insert(path, state);
                stats.waiting += 1;
            }
        }
        self.seen = current;
        Ok(stats)
    }

    /// Ingest one settled file and move it to `processed/`. An `Err` is the
    /// reason it failed (the caller moves it to `failed/`).
    async fn ingest(&self, path: &Path, len: u64) -> Result<(), String> {
        if usize::try_from(len).map_or(true, |len| len > self.max_bytes) {
            return Err(format!(
                "file is larger than MAX_UPLOAD_BYTES ({} bytes)",
                self.max_bytes
            ));
        }
        let bytes = tokio::fs::read(path).await.map_err(|e| e.to_string())?;
        let filename = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ingested = self
            .ingestor
            .ingest(Upload {
                filename,
                bytes,
                // A dropped file comes with no summary; set one later with
                // `set_description` or `PATCH /api/documents/{id}`.
                description: Err(DescriptionError::Missing),
                metadata: Metadata::default(),
                // Exempt from the description and amount rules.
                origin: Origin::Inbox,
                source: SOURCE.to_owned(),
                extra: serde_json::Map::new(),
            })
            .await
            .map_err(|e| e.to_string())?;
        tracing::info!(
            file = %path.display(),
            document_id = ingested.document_id,
            duplicate = ingested.duplicate,
            "inbox file ingested"
        );
        self.move_to(path, PROCESSED, None)
            .await
            .map_err(|e| format!("ingested, but cannot move to {PROCESSED}/: {e}"))
    }

    /// Move `path` into `subdir`, never overwriting an earlier file of the
    /// same name. With `error`, also write `<name>.error.txt`.
    async fn move_to(&self, path: &Path, subdir: &str, error: Option<&str>) -> io::Result<()> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let dir = self.dir.join(subdir);
        let mut target = dir.join(&*name);
        if tokio::fs::try_exists(&target).await? {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            target = dir.join(format!("{stamp}-{name}"));
        }
        tokio::fs::rename(path, &target).await?;
        if let Some(error) = error {
            let mut note = target.into_os_string();
            note.push(".error.txt");
            tokio::fs::write(note, format!("{error}\n")).await?;
        }
        Ok(())
    }
}

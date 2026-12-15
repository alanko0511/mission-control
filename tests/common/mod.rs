//! Shared helpers for the integration tests.

#![allow(dead_code)]

pub mod api;
pub mod pdf;

use std::sync::Arc;
use std::time::Duration;

use mission_control::extract::ocr::{Ocr, OcrError};
use mission_control::extract::{
    ExtractError, Extracted, Extractor, FileKind, LocalExtractor, Method,
};
use mission_control::http::AppState;
use mission_control::ingest::Ingestor;
use mission_control::mcp::McpSettings;
use mission_control::originals::OriginalsStore;
use mission_control::query::Sandbox;
use mission_control::search::{MemoryIndex, SearchIndex};
use sqlx::PgPool;
use tempfile::TempDir;

/// Returns `"extracted <n> bytes"` for every file, or the configured error.
pub struct FakeExtractor(pub Result<(), ExtractError>);

impl Extractor for FakeExtractor {
    fn extract(&self, bytes: &[u8], _: FileKind) -> Result<Extracted, ExtractError> {
        self.0.clone().map(|()| Extracted {
            markdown: format!("extracted {} bytes", bytes.len()),
            method: Method::Anydoc,
        })
    }
}

pub fn ok_extractor() -> Arc<dyn Extractor> {
    Arc::new(FakeExtractor(Ok(())))
}

/// The real local extractor, without OCR models.
pub fn local_extractor() -> Arc<dyn Extractor> {
    struct NoOcr;
    impl Ocr for NoOcr {
        fn recognize(&self, _: image::RgbImage) -> Result<String, OcrError> {
            Err(OcrError::NotConfigured)
        }
    }
    Arc::new(LocalExtractor::new(NoOcr))
}

/// A short email message (`.eml`).
pub const EML: &str = "From: Example Utility <billing@example.com>\r\n\
    To: sam@example.com\r\n\
    Subject: Your March bill\r\n\
    Date: Tue, 31 Mar 2026 08:00:00 -0400\r\n\
    \r\n\
    Amount due: 61.20\r\n";

/// An ingestor over a fresh temp originals dir (kept alive by the returned
/// `TempDir`) and the given extractor and index.
pub struct Harness {
    pub ingestor: Arc<Ingestor>,
    pub index: Arc<MemoryIndex>,
    pub originals: TempDir,
}

impl Harness {
    pub fn new(db: &PgPool, extractor: Arc<dyn Extractor>, index: MemoryIndex) -> Self {
        let originals = tempfile::tempdir().unwrap();
        let index = Arc::new(index);
        let ingestor = Arc::new(Ingestor::new(
            db.clone(),
            OriginalsStore::new(originals.path()),
            extractor,
            index.clone() as Arc<dyn SearchIndex>,
        ));
        Self {
            ingestor,
            index,
            originals,
        }
    }

    pub fn basic(db: &PgPool) -> Self {
        Self::new(db, ok_extractor(), MemoryIndex::default())
    }

    pub fn state(&self, db: &PgPool, max_upload_bytes: usize) -> AppState {
        AppState {
            db: db.clone(),
            search: self.index.clone(),
            ingestor: self.ingestor.clone(),
            max_upload_bytes,
            public_base_url: "https://records.example.com".into(),
            sandbox: Sandbox {
                timeout: Duration::from_secs(5),
                max_rows: 100,
                max_bytes: 1024 * 1024,
                role: None,
            },
            mcp: McpSettings {
                allowed_hosts: vec!["localhost".into()],
                max_body_bytes: 64 * 1024,
            },
            ui_basic_auth: None,
        }
    }
}

/// A valid description for uploads whose description is not under test.
pub const DESCRIPTION: &str = "A test document.";

pub const BOUNDARY: &str = "test-boundary-7MA4YWxkTrZu0gW";

/// A multipart body: text fields, then optionally a file.
pub fn multipart(fields: &[(&str, &str)], file: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some((filename, bytes)) = file {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

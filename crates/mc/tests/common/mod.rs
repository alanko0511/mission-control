//! A real mission-control server on a random local port (fresh
//! `#[sqlx::test]` database, in-memory search index, fake extractor) and a
//! runner for the `mc` binary with a clean environment.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use mission_control::description::Description;
use mission_control::extract::{ExtractError, Extracted, Extractor, FileKind, Method};
use mission_control::http::{AppState, router};
use mission_control::ingest::{Ingestor, Metadata, Upload};
use mission_control::mcp::McpSettings;
use mission_control::originals::OriginalsStore;
use mission_control::query::Sandbox;
use mission_control::records::{self, NewRecord};
use mission_control::search::{MemoryIndex, SearchIndex};
use mission_control::tokens::{self, Scope};
use serde_json::Value;
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

/// Every document's extracted text is `"extracted <n> bytes"`.
struct FakeExtractor;

impl Extractor for FakeExtractor {
    fn extract(&self, bytes: &[u8], _: FileKind) -> Result<Extracted, ExtractError> {
        Ok(Extracted {
            markdown: format!("extracted {} bytes", bytes.len()),
            method: Method::Anydoc,
        })
    }
}

/// A description for documents whose description is not under test.
pub const DESCRIPTION: &str = "A test document.";

/// Largest file the test server accepts.
pub const MAX_UPLOAD_BYTES: usize = 64 * 1024;

pub struct Server {
    pub db: PgPool,
    pub url: String,
    pub index: Arc<MemoryIndex>,
    pub ingestor: Arc<Ingestor>,
    pub originals: TempDir,
    /// Working directory, `HOME` and `XDG_CONFIG_HOME` of every `mc` run.
    pub home: TempDir,
}

impl Server {
    pub async fn start(db: PgPool) -> Self {
        let originals = tempfile::tempdir().unwrap();
        let index = Arc::new(MemoryIndex::default());
        let ingestor = Arc::new(Ingestor::new(
            db.clone(),
            OriginalsStore::new(originals.path()),
            Arc::new(FakeExtractor),
            index.clone() as Arc<dyn SearchIndex>,
        ));
        let state = AppState {
            db: db.clone(),
            search: index.clone(),
            ingestor: ingestor.clone(),
            max_upload_bytes: MAX_UPLOAD_BYTES,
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
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router(state)).await });
        Self {
            db,
            url,
            index,
            ingestor,
            originals,
            home: tempfile::tempdir().unwrap(),
        }
    }

    pub async fn token(&self, name: &str, scopes: &[Scope]) -> String {
        tokens::create(&self.db, name, scopes).await.unwrap()
    }

    /// A token with both scopes.
    pub async fn admin(&self) -> String {
        self.token("example-bot", &[Scope::Read, Scope::Write])
            .await
    }

    /// Ingest `bytes` as `filename` directly; returns the document id.
    pub async fn add(&self, filename: &str, bytes: &[u8], metadata: Value) -> i64 {
        let metadata: Metadata = serde_json::from_value(metadata).unwrap();
        self.ingestor
            .ingest(Upload {
                filename: filename.into(),
                bytes: bytes.to_vec(),
                description: Some(Description::parse(DESCRIPTION).unwrap()),
                metadata,
                source: "test-bot".into(),
                extra: serde_json::Map::new(),
            })
            .await
            .unwrap()
            .document_id
    }

    pub async fn add_records(&self, records: Value) {
        let records: Vec<NewRecord> = serde_json::from_value(records).unwrap();
        records::upsert(&self.db, self.index.as_ref(), "test-bot", records)
            .await
            .unwrap();
    }

    /// `mc` pointed at this server with `token` (through `MC_TOKEN`).
    pub fn mc(&self, token: &str) -> Mc {
        Mc::new(self.home.path())
            .env("MC_ENDPOINT", &self.url)
            .env("MC_TOKEN", token)
    }
}

/// One `mc` invocation. The environment is cleared except for `PATH`,
/// so no real configuration of the machine running the tests leaks in.
pub struct Mc {
    command: tokio::process::Command,
    stdin: Option<Vec<u8>>,
}

pub struct Output {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "stdout is not JSON ({e}): {}\nstderr: {}",
                self.stdout(),
                self.stderr
            )
        })
    }

    /// Asserts the exit code, showing both streams if it differs.
    pub fn assert_code(&self, code: i32) -> &Self {
        assert_eq!(
            self.code,
            code,
            "stdout: {}\nstderr: {}",
            self.stdout(),
            self.stderr
        );
        self
    }

    /// Asserts `secret` appears in neither stream.
    pub fn assert_hides(&self, secret: &str) -> &Self {
        assert!(!self.stdout().contains(secret), "stdout leaks the token");
        assert!(!self.stderr.contains(secret), "stderr leaks the token");
        self
    }
}

impl Mc {
    pub fn new(home: &Path) -> Self {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_mc"));
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .current_dir(home)
            .stdin(Stdio::null());
        Self {
            command,
            stdin: None,
        }
    }

    pub fn env(mut self, key: &str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        self.command.env(key, value);
        self
    }

    pub fn env_remove(mut self, key: &str) -> Self {
        self.command.env_remove(key);
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.command.current_dir(dir.into());
        self
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self.command.stdin(Stdio::piped());
        self
    }

    pub async fn run<I, S>(mut self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.command.spawn().expect("run mc");
        if let Some(bytes) = self.stdin.take() {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&bytes).await.unwrap();
            drop(stdin);
        }
        let output = child.wait_with_output().await.unwrap();
        Output {
            code: output.status.code().expect("mc exited by a signal"),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

/// A one-shot HTTP server answering every request with `head` (status
/// line and headers, without the blank line) and `body`. Returns its URL.
pub async fn fake_server(head: &str, body: &'static [u8]) -> String {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let head = format!(
        "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body).await;
        }
    });
    url
}

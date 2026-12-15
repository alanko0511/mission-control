//! A real mission-control server on a random local port (fresh
//! `#[sqlx::test]` database, in-memory search index, fake extractor) and a
//! runner for the `mc` binary with a clean environment.
//!
//! The runner finds `mc` through `CARGO_BIN_EXE_mc`, which cargo sets when
//! it runs the `mc` package's integration tests.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::Context;
use mission_control::http::router;
use mission_control::ingest::Metadata;
use mission_control::tokens::{self, Scope};
use serde_json::Value;
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::Harness;

/// Largest file the test server accepts.
pub const MAX_UPLOAD_BYTES: usize = 64 * 1024;

pub struct Server {
    pub db: PgPool,
    pub url: String,
    /// The server's ingestor, search index and originals directory.
    pub harness: Harness,
    /// Working directory, `HOME` and `XDG_CONFIG_HOME` of every `mc` run.
    pub home: TempDir,
}

impl Server {
    pub async fn start(db: PgPool) -> anyhow::Result<Self> {
        let harness = Harness::basic(&db)?;
        let state = harness.state(&db, MAX_UPLOAD_BYTES);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, router(state)).await });
        Ok(Self {
            db,
            url,
            harness,
            home: tempfile::tempdir().context("create the mc home temp dir")?,
        })
    }

    pub async fn token(&self, name: &str, scopes: &[Scope]) -> anyhow::Result<String> {
        Ok(tokens::create(&self.db, name, scopes).await?)
    }

    /// A token with both scopes.
    pub async fn admin(&self) -> anyhow::Result<String> {
        self.token("example-bot", &[Scope::Read, Scope::Write])
            .await
    }

    /// Ingest `bytes` as `filename` directly; returns the document id.
    pub async fn add(&self, filename: &str, bytes: &[u8], metadata: Value) -> anyhow::Result<i64> {
        let metadata: Metadata = serde_json::from_value(metadata)?;
        self.harness.add(filename, bytes, metadata).await
    }

    pub async fn add_records(&self, records: Value) -> anyhow::Result<()> {
        self.harness.add_records(&self.db, records).await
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

    /// Stdout as JSON; the error shows both streams if it is not.
    pub fn json(&self) -> anyhow::Result<Value> {
        serde_json::from_slice(&self.stdout).with_context(|| {
            format!(
                "stdout is not JSON: {}\nstderr: {}",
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
        // Unset outside `cargo test`: then spawning fails in `run`.
        let program = std::env::var_os("CARGO_BIN_EXE_mc").unwrap_or_default();
        let mut command = tokio::process::Command::new(program);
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

    pub fn env(mut self, key: &str, value: impl AsRef<OsStr>) -> Self {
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

    pub async fn run<I, S>(mut self, args: I) -> anyhow::Result<Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.command.spawn().with_context(|| {
            format!(
                "run mc ({:?}, from CARGO_BIN_EXE_mc, which cargo sets for the mc package's tests)",
                self.command.as_std().get_program()
            )
        })?;
        if let Some(bytes) = self.stdin.take() {
            let mut stdin = child.stdin.take().context("mc has no stdin pipe")?;
            stdin.write_all(&bytes).await?;
            drop(stdin);
        }
        let output = child.wait_with_output().await?;
        Ok(Output {
            code: output.status.code().context("mc exited by a signal")?,
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// A one-shot HTTP server answering every request with `head` (status
/// line and headers, without the blank line) and `body`. Returns its URL.
pub async fn fake_server(head: &str, body: &'static [u8]) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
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
    Ok(url)
}

//! A client for the `/api/v1` router in tests: bearer tokens, requests
//! and replies with the v1 error shape.

use anyhow::{Context, ensure};
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt;
use mission_control::http::router;
use mission_control::ingest::Metadata;
use mission_control::tokens::{self, Scope};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

use crate::{BOUNDARY, Harness};

pub struct Api {
    pub db: PgPool,
    pub harness: Harness,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
}

impl Reply {
    /// The body as JSON; the error shows the body if it is not.
    pub fn json(&self) -> anyhow::Result<Value> {
        serde_json::from_slice(&self.bytes)
            .with_context(|| format!("not JSON: {}", String::from_utf8_lossy(&self.bytes)))
    }

    /// The header's value, or `""` without one.
    pub fn header(&self, name: impl header::AsHeaderName) -> anyhow::Result<&str> {
        match self.headers.get(name) {
            Some(value) => value.to_str().context("header value is not visible ASCII"),
            None => Ok(""),
        }
    }

    /// Checks the v1 error shape and returns its code.
    pub fn error_code(&self) -> anyhow::Result<String> {
        let body = self.json()?;
        let error = &body["error"];
        ensure!(error["message"].is_string(), "no error.message: {body}");
        let fields = error.as_object().context("error is not an object")?.len();
        ensure!(fields == 2, "only code and message: {body}");
        Ok(error["code"].as_str().context("no error.code")?.to_owned())
    }
}

impl Api {
    pub fn new(db: PgPool) -> anyhow::Result<Self> {
        let harness = Harness::basic(&db)?;
        Ok(Self { db, harness })
    }

    pub async fn token(&self, name: &str, scopes: &[Scope]) -> anyhow::Result<String> {
        Ok(tokens::create(&self.db, name, scopes).await?)
    }

    pub async fn reader(&self) -> anyhow::Result<String> {
        self.token("reader-bot", &[Scope::Read]).await
    }

    pub async fn writer(&self) -> anyhow::Result<String> {
        self.token("writer-bot", &[Scope::Write]).await
    }

    pub async fn send(&self, request: Request<Body>) -> anyhow::Result<Reply> {
        let response = router(self.harness.state(&self.db, 4096))
            .oneshot(request)
            .await?;
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await?.to_bytes().to_vec();
        Ok(Reply {
            status,
            headers,
            bytes,
        })
    }

    pub fn authorized(
        builder: axum::http::request::Builder,
        token: Option<&str>,
    ) -> axum::http::request::Builder {
        match token {
            Some(token) => builder.header(header::AUTHORIZATION, format!("Bearer {token}")),
            None => builder,
        }
    }

    /// `POST` a multipart body built by [`crate::multipart`].
    pub async fn post_form(
        &self,
        token: Option<&str>,
        path: &str,
        body: Vec<u8>,
    ) -> anyhow::Result<Reply> {
        let request = Self::authorized(Request::post(path), token)
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))?;
        self.send(request).await
    }

    /// Send a JSON body with `method`.
    pub async fn send_json(
        &self,
        method: &str,
        token: Option<&str>,
        path: &str,
        body: &Value,
    ) -> anyhow::Result<Reply> {
        let request = Self::authorized(Request::builder().method(method).uri(path), token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))?;
        self.send(request).await
    }

    pub async fn get(&self, token: Option<&str>, path: &str) -> anyhow::Result<Reply> {
        let request = Self::authorized(Request::get(path), token).body(Body::empty())?;
        self.send(request).await
    }

    /// Ingest `bytes` as `filename`; returns the document id.
    pub async fn add(
        &self,
        filename: &str,
        bytes: &[u8],
        metadata: Metadata,
    ) -> anyhow::Result<i64> {
        self.harness.add(filename, bytes, metadata).await
    }

    pub async fn add_records(&self, records: Value) -> anyhow::Result<()> {
        self.harness.add_records(&self.db, records).await
    }
}

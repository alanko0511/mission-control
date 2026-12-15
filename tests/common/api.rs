//! A client for the `/api/v1` router in tests: bearer tokens, requests
//! and replies with the v1 error shape.

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use http_body_util::BodyExt;
use mission_control::description::Description;
use mission_control::http::router;
use mission_control::ingest::{Metadata, Upload};
use mission_control::records::{self, NewRecord};
use mission_control::tokens::{self, Scope};
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

use super::{BOUNDARY, DESCRIPTION, Harness};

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
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.bytes)))
    }

    pub fn header(&self, name: impl header::AsHeaderName) -> &str {
        self.headers
            .get(name)
            .map(|value| value.to_str().unwrap())
            .unwrap_or_default()
    }

    /// Asserts the v1 error shape and returns its code.
    pub fn error_code(&self) -> String {
        let body = self.json();
        let error = &body["error"];
        assert!(error["message"].is_string(), "{body}");
        assert_eq!(
            error.as_object().unwrap().len(),
            2,
            "only code and message: {body}"
        );
        error["code"].as_str().expect("error.code").to_owned()
    }
}

impl Api {
    pub fn new(db: PgPool) -> Self {
        let harness = Harness::basic(&db);
        Self { db, harness }
    }

    pub async fn token(&self, name: &str, scopes: &[Scope]) -> String {
        tokens::create(&self.db, name, scopes).await.unwrap()
    }

    pub async fn reader(&self) -> String {
        self.token("reader-bot", &[Scope::Read]).await
    }

    pub async fn send(&self, request: Request<Body>) -> Reply {
        let response = router(self.harness.state(&self.db, 4096))
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Reply {
            status,
            headers,
            bytes,
        }
    }

    pub async fn writer(&self) -> String {
        self.token("writer-bot", &[Scope::Write]).await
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

    /// `POST` a multipart body built by [`multipart`].
    pub async fn post_form(&self, token: Option<&str>, path: &str, body: Vec<u8>) -> Reply {
        let request = Self::authorized(Request::post(path), token)
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }

    /// Send a JSON body with `method`.
    pub async fn send_json(
        &self,
        method: &str,
        token: Option<&str>,
        path: &str,
        body: &Value,
    ) -> Reply {
        let request = Self::authorized(Request::builder().method(method).uri(path), token)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(request).await
    }

    pub async fn get(&self, token: Option<&str>, path: &str) -> Reply {
        let mut request = Request::get(path);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    /// Ingest `bytes` as `filename`; returns the document id.
    pub async fn add(&self, filename: &str, bytes: &[u8], metadata: Metadata) -> i64 {
        self.harness
            .ingestor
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
        records::upsert(&self.db, self.harness.index.as_ref(), "test-bot", records)
            .await
            .unwrap();
    }
}

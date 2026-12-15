//! HTTP calls to `/api/v1` and the mapping of their failures to exit codes.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use ureq::http::Response;
use ureq::tls::TlsConfig;
use ureq::{Agent, Body};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::exit::Exit;

/// Methods that carry a JSON body.
#[derive(Debug, Clone, Copy)]
pub enum Method {
    Put,
    Post,
}

/// Largest JSON reply read (a document's extracted text can be long).
const MAX_JSON_BYTES: u64 = 256 * 1024 * 1024;

pub struct Client {
    agent: Agent,
    config: Config,
}

impl Client {
    pub fn new(config: Config) -> Self {
        // ring rather than aws-lc-rs keeps the build free of cmake and C++
        // toolchains; rustls deprecates it only for lacking post-quantum
        // key exchange.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .user_agent(concat!("mc/", env!("CARGO_PKG_VERSION")))
            .tls_config(tls)
            .build()
            .new_agent();
        Self { agent, config }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.config.endpoint)
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.config.token.expose())
    }

    /// `GET` a JSON resource; `query` pairs are URL-encoded.
    pub fn get_json(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        let mut request = self.agent.get(self.url(path));
        for (key, value) in query {
            request = request.query(*key, value);
        }
        let response = request
            .header("Authorization", self.bearer())
            .call()
            .map_err(network)?;
        json(check(response)?)
    }

    /// `GET` a file: its headers and a streaming reader of its bytes.
    pub fn get_file(
        &self,
        path: &str,
    ) -> Result<(ureq::http::HeaderMap, ureq::BodyReader<'static>)> {
        let response = self
            .agent
            .get(self.url(path))
            .header("Authorization", self.bearer())
            .call()
            .map_err(network)?;
        let (parts, body) = check(response)?.into_parts();
        Ok((parts.headers, body.into_reader()))
    }

    /// `POST` a `multipart/form-data` body.
    pub fn post_multipart(&self, path: &str, boundary: &str, body: Vec<u8>) -> Result<Value> {
        let response = self
            .agent
            .post(self.url(path))
            .header("Authorization", self.bearer())
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .send(body)
            .map_err(network)?;
        json(check(response)?)
    }

    /// Send a JSON body; returns the JSON reply.
    pub fn send_json(&self, method: Method, path: &str, body: &Value) -> Result<Value> {
        let request = match method {
            Method::Put => self.agent.put(self.url(path)),
            Method::Post => self.agent.post(self.url(path)),
        };
        let response = request
            .header("Authorization", self.bearer())
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(network)?;
        json(check(response)?)
    }
}

/// A transport failure (no HTTP status).
fn network(e: ureq::Error) -> Error {
    Error::new(Exit::Network, format!("cannot reach the server: {e}"))
}

/// Pass a 2xx response through; turn anything else into an [`Error`]
/// carrying the server's `{"error": {"code", "message"}}`.
fn check(mut response: Response<Body>) -> Result<Response<Body>> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let exit = match status.as_u16() {
        401 | 403 => Exit::Auth,
        404 | 410 => Exit::NotFound,
        500..=599 => Exit::Server,
        400..=499 => Exit::Invalid,
        _ => Exit::Other,
    };
    let body = response.body_mut().read_to_string().unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            let error = v.get("error")?;
            Some(format!(
                "{}: {}",
                error.get("code")?.as_str()?,
                error.get("message")?.as_str()?
            ))
        })
        .unwrap_or_else(|| "no error details".to_owned());
    Err(Error::new(
        exit,
        format!("HTTP {} {detail}", status.as_u16()),
    ))
}

fn json(mut response: Response<Body>) -> Result<Value> {
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_JSON_BYTES)
        .read_to_string()
        .map_err(|e| Error::new(Exit::Network, format!("cannot read the response: {e}")))?;
    serde_json::from_str(&body)
        .map_err(|e| Error::other(format!("the server sent invalid JSON: {e}")))
}

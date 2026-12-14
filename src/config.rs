//! Runtime configuration, read from environment variables.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::extract::ocr::{OcrConfig, OcrLanguage};
use crate::ui::auth::BasicCredentials;

const DEFAULT_MEILI_URL: &str = "http://127.0.0.1:7700";
const DEFAULT_ORIGINALS_DIR: &str = "./data/originals";
const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
const DEFAULT_MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;
const DEFAULT_INBOX_POLL_SECS: u64 = 30;
/// rmcp's default: loopback only (protects against DNS rebinding).
const DEFAULT_MCP_ALLOWED_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
/// Room for the JSON-RPC envelope and metadata around a base64 file.
const MCP_BODY_OVERHEAD: usize = 1024 * 1024;
const DEFAULT_QUERY_TIMEOUT_SECS: u64 = 5;
const DEFAULT_QUERY_MAX_ROWS: usize = 500;

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// Postgres connection string (`DATABASE_URL`, required).
    pub database_url: String,
    /// Meilisearch base URL (`MEILI_URL`).
    pub meili_url: String,
    /// Meilisearch API key (`MEILI_MASTER_KEY`); unset for a keyless dev instance.
    pub meili_master_key: Option<String>,
    /// Root of the originals store (`ORIGINALS_DIR`).
    pub originals_dir: PathBuf,
    /// Optional watched inbox directory (`INBOX_DIR`).
    pub inbox_dir: Option<PathBuf>,
    /// HTTP listen address (`BIND_ADDR`).
    pub bind_addr: SocketAddr,
    /// How often the inbox is scanned (`INBOX_POLL_SECS`).
    pub inbox_poll: Duration,
    /// Maximum accepted upload size in bytes (`MAX_UPLOAD_BYTES`).
    pub max_upload_bytes: usize,
    /// OCR models (`OCR_MODELS_DIR`), language (`OCR_LANGUAGE`) and the ONNX
    /// Runtime library (`ORT_DYLIB_PATH`). Only checked when OCR is needed.
    pub ocr: OcrConfig,
    /// Base URL used in links handed to bots (`PUBLIC_BASE_URL`), without a
    /// trailing slash. Defaults to `http://<BIND_ADDR>`.
    pub public_base_url: String,
    /// `Host` header values the MCP endpoint accepts (`MCP_ALLOWED_HOSTS`,
    /// comma-separated `host` or `host:port`).
    pub mcp_allowed_hosts: Vec<String>,
    /// Largest MCP request body (`MCP_MAX_BODY_BYTES`). Defaults to what a
    /// base64-encoded `MAX_UPLOAD_BYTES` file needs.
    pub mcp_max_body_bytes: usize,
    /// `statement_timeout` for the `query` tool (`QUERY_TIMEOUT_SECS`).
    pub query_timeout: Duration,
    /// Row cap for the `query` tool (`QUERY_MAX_ROWS`).
    pub query_max_rows: usize,
    /// Postgres role the `query` tool runs as (`QUERY_ROLE`), if set.
    pub query_role: Option<String>,
    /// HTTP basic auth for the web UI (`UI_BASIC_AUTH_USER` and
    /// `UI_BASIC_AUTH_PASSWORD`, both or neither); off when unset.
    pub ui_basic_auth: Option<BasicCredentials>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0} is required but not set")]
    Missing(&'static str),
    #[error("{key} is invalid: {reason}")]
    Invalid { key: &'static str, reason: String },
}

impl Config {
    /// Read the configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Read the configuration through `lookup`. Empty values count as unset,
    /// so `KEY=` in an env file falls back to the default.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());

        let database_url = get("DATABASE_URL").ok_or(ConfigError::Missing("DATABASE_URL"))?;
        if !database_url.starts_with("postgres://") && !database_url.starts_with("postgresql://") {
            return Err(invalid("DATABASE_URL", "must start with postgres://"));
        }

        let meili_url = get("MEILI_URL").unwrap_or_else(|| DEFAULT_MEILI_URL.to_owned());
        if !meili_url.starts_with("http://") && !meili_url.starts_with("https://") {
            return Err(invalid("MEILI_URL", "must start with http:// or https://"));
        }
        let meili_url = meili_url.trim_end_matches('/').to_owned();

        let bind_addr = parse_bind_addr(get("BIND_ADDR"))?;

        let positive = |key: &'static str, default: u64| -> Result<u64, ConfigError> {
            match get(key) {
                None => Ok(default),
                Some(raw) => match raw.trim().parse::<u64>() {
                    Ok(value) if value > 0 => Ok(value),
                    _ => Err(invalid(key, "expected a positive integer")),
                },
            }
        };
        let size = |key: &'static str, default: usize| -> Result<usize, ConfigError> {
            usize::try_from(positive(key, default as u64)?).map_err(|_| invalid(key, "too large"))
        };

        let max_upload_bytes = size("MAX_UPLOAD_BYTES", DEFAULT_MAX_UPLOAD_BYTES)?;
        let inbox_poll = Duration::from_secs(positive("INBOX_POLL_SECS", DEFAULT_INBOX_POLL_SECS)?);

        let public_base_url =
            get("PUBLIC_BASE_URL").unwrap_or_else(|| format!("http://{bind_addr}"));
        if !public_base_url.starts_with("http://") && !public_base_url.starts_with("https://") {
            return Err(invalid(
                "PUBLIC_BASE_URL",
                "must start with http:// or https://",
            ));
        }
        let public_base_url = public_base_url.trim_end_matches('/').to_owned();

        let mcp_allowed_hosts = match get("MCP_ALLOWED_HOSTS") {
            None => DEFAULT_MCP_ALLOWED_HOSTS.map(str::to_owned).to_vec(),
            Some(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect(),
        };
        let base64_upload = max_upload_bytes.div_ceil(3).saturating_mul(4);
        let mcp_max_body_bytes = size(
            "MCP_MAX_BODY_BYTES",
            base64_upload.saturating_add(MCP_BODY_OVERHEAD),
        )?;

        let query_timeout =
            Duration::from_secs(positive("QUERY_TIMEOUT_SECS", DEFAULT_QUERY_TIMEOUT_SECS)?);
        let query_max_rows = size("QUERY_MAX_ROWS", DEFAULT_QUERY_MAX_ROWS)?;
        let query_role = get("QUERY_ROLE").map(|role| role.trim().to_owned());
        if let Some(role) = &query_role
            && !is_plain_identifier(role)
        {
            return Err(invalid(
                "QUERY_ROLE",
                "expected a lowercase role name like mc_reader",
            ));
        }

        let ui_basic_auth = match (get("UI_BASIC_AUTH_USER"), get("UI_BASIC_AUTH_PASSWORD")) {
            (None, None) => None,
            (Some(user), Some(password)) => {
                if user.contains(':') {
                    return Err(invalid("UI_BASIC_AUTH_USER", "must not contain ':'"));
                }
                Some(BasicCredentials::new(user, password))
            }
            (Some(_), None) => {
                return Err(invalid(
                    "UI_BASIC_AUTH_PASSWORD",
                    "must be set together with UI_BASIC_AUTH_USER",
                ));
            }
            (None, Some(_)) => {
                return Err(invalid(
                    "UI_BASIC_AUTH_USER",
                    "must be set together with UI_BASIC_AUTH_PASSWORD",
                ));
            }
        };

        let ocr = OcrConfig {
            models_dir: get("OCR_MODELS_DIR").map(PathBuf::from),
            language: match get("OCR_LANGUAGE") {
                None => OcrLanguage::default(),
                Some(raw) => raw
                    .parse()
                    .map_err(|e: String| invalid("OCR_LANGUAGE", &e))?,
            },
            ort_dylib: get("ORT_DYLIB_PATH").map(PathBuf::from),
        };

        Ok(Self {
            database_url,
            meili_url,
            meili_master_key: get("MEILI_MASTER_KEY"),
            originals_dir: get("ORIGINALS_DIR")
                .unwrap_or_else(|| DEFAULT_ORIGINALS_DIR.to_owned())
                .into(),
            inbox_dir: get("INBOX_DIR").map(PathBuf::from),
            bind_addr,
            inbox_poll,
            max_upload_bytes,
            ocr,
            public_base_url,
            mcp_allowed_hosts,
            mcp_max_body_bytes,
            query_timeout,
            query_max_rows,
            query_role,
            ui_basic_auth,
        })
    }
}

/// Only `BIND_ADDR` (default `127.0.0.1:8080`), for commands such as
/// `healthcheck` that must not need the rest of the configuration.
pub fn bind_addr_from_env() -> Result<SocketAddr, ConfigError> {
    parse_bind_addr(
        std::env::var("BIND_ADDR")
            .ok()
            .filter(|v| !v.trim().is_empty()),
    )
}

fn parse_bind_addr(raw: Option<String>) -> Result<SocketAddr, ConfigError> {
    raw.as_deref()
        .unwrap_or(DEFAULT_BIND_ADDR)
        .parse()
        .map_err(|_| invalid("BIND_ADDR", "expected an address like 127.0.0.1:8080"))
}

/// `[a-z_][a-z0-9_]*`: a role name that needs no quoting.
fn is_plain_identifier(value: &str) -> bool {
    value.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

fn invalid(key: &'static str, reason: &str) -> ConfigError {
    ConfigError::Invalid {
        key,
        reason: reason.to_owned(),
    }
}

/// Secrets are redacted so the config can be logged safely.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &redact_url_password(&self.database_url))
            .field("meili_url", &self.meili_url)
            .field(
                "meili_master_key",
                &self.meili_master_key.as_ref().map(|_| "<redacted>"),
            )
            .field("originals_dir", &self.originals_dir)
            .field("inbox_dir", &self.inbox_dir)
            .field("bind_addr", &self.bind_addr)
            .field("inbox_poll", &self.inbox_poll)
            .field("max_upload_bytes", &self.max_upload_bytes)
            .field("ocr", &self.ocr)
            .field("public_base_url", &self.public_base_url)
            .field("mcp_allowed_hosts", &self.mcp_allowed_hosts)
            .field("mcp_max_body_bytes", &self.mcp_max_body_bytes)
            .field("query_timeout", &self.query_timeout)
            .field("query_max_rows", &self.query_max_rows)
            .field("query_role", &self.query_role)
            .field("ui_basic_auth", &self.ui_basic_auth)
            .finish()
    }
}

/// Replace the password in `scheme://user:password@host/...` with `<redacted>`.
fn redact_url_password(url: &str) -> String {
    let Some(scheme_end) = url.find("://").map(|i| i + 3) else {
        return url.to_owned();
    };
    let authority_end = url[scheme_end..]
        .find(['/', '?'])
        .map_or(url.len(), |i| scheme_end + i);
    let Some(at) = url[scheme_end..authority_end]
        .rfind('@')
        .map(|i| scheme_end + i)
    else {
        return url.to_owned();
    };
    match url[scheme_end..at].find(':').map(|i| scheme_end + i) {
        Some(colon) => format!("{}<redacted>{}", &url[..=colon], &url[at..]),
        None => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const DB: &str = "postgres://app:s3cret@db.example.com:5432/app";

    fn config(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|key| vars.get(key).cloned())
    }

    #[test]
    fn database_url_is_required() {
        assert_eq!(config(&[]), Err(ConfigError::Missing("DATABASE_URL")));
        assert_eq!(
            config(&[("DATABASE_URL", "  ")]),
            Err(ConfigError::Missing("DATABASE_URL"))
        );
    }

    #[test]
    fn defaults_apply_when_only_database_url_is_set() {
        let config = config(&[("DATABASE_URL", DB)]).unwrap();
        assert_eq!(config.database_url, DB);
        assert_eq!(config.meili_url, "http://127.0.0.1:7700");
        assert_eq!(config.meili_master_key, None);
        assert_eq!(config.originals_dir, PathBuf::from("./data/originals"));
        assert_eq!(config.inbox_dir, None);
        assert_eq!(config.bind_addr, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(config.max_upload_bytes, 50 * 1024 * 1024);
        assert_eq!(config.inbox_poll, Duration::from_secs(30));
        assert_eq!(config.ocr, OcrConfig::default());
        assert_eq!(config.public_base_url, "http://127.0.0.1:8080");
        assert_eq!(config.mcp_allowed_hosts, ["localhost", "127.0.0.1", "::1"]);
        // Base64 grows a file by 4/3; leave 1 MiB for the JSON around it.
        assert_eq!(
            config.mcp_max_body_bytes,
            50 * 1024 * 1024 / 3 * 4 + 4 + 1024 * 1024
        );
        assert_eq!(config.query_timeout, Duration::from_secs(5));
        assert_eq!(config.query_max_rows, 500);
        assert_eq!(config.query_role, None);
    }

    #[test]
    fn mcp_and_query_settings_are_read() {
        let config = config(&[
            ("DATABASE_URL", DB),
            ("PUBLIC_BASE_URL", "https://records.example.com/"),
            (
                "MCP_ALLOWED_HOSTS",
                " records.example.com, 192.0.2.10:8080 ,,",
            ),
            ("MCP_MAX_BODY_BYTES", "1000"),
            ("QUERY_TIMEOUT_SECS", "2"),
            ("QUERY_MAX_ROWS", "50"),
            ("QUERY_ROLE", "mc_reader"),
        ])
        .unwrap();
        assert_eq!(config.public_base_url, "https://records.example.com");
        assert_eq!(
            config.mcp_allowed_hosts,
            ["records.example.com", "192.0.2.10:8080"]
        );
        assert_eq!(config.mcp_max_body_bytes, 1000);
        assert_eq!(config.query_timeout, Duration::from_secs(2));
        assert_eq!(config.query_max_rows, 50);
        assert_eq!(config.query_role.as_deref(), Some("mc_reader"));
    }

    #[test]
    fn every_variable_is_read() {
        let config = config(&[
            ("DATABASE_URL", DB),
            ("MEILI_URL", "https://search.example.com/"),
            ("MEILI_MASTER_KEY", "key"),
            ("ORIGINALS_DIR", "/srv/originals"),
            ("INBOX_DIR", "/srv/inbox"),
            ("BIND_ADDR", "0.0.0.0:9000"),
            ("MAX_UPLOAD_BYTES", "1024"),
            ("INBOX_POLL_SECS", "5"),
            ("OCR_MODELS_DIR", "/srv/models"),
            ("OCR_LANGUAGE", "latin"),
            ("ORT_DYLIB_PATH", "/usr/lib/libonnxruntime.so"),
        ])
        .unwrap();
        assert_eq!(config.meili_url, "https://search.example.com");
        assert_eq!(config.meili_master_key.as_deref(), Some("key"));
        assert_eq!(config.originals_dir, PathBuf::from("/srv/originals"));
        assert_eq!(config.inbox_dir, Some(PathBuf::from("/srv/inbox")));
        assert_eq!(config.bind_addr, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(config.max_upload_bytes, 1024);
        assert_eq!(config.inbox_poll, Duration::from_secs(5));
        assert_eq!(
            config.ocr,
            OcrConfig {
                models_dir: Some(PathBuf::from("/srv/models")),
                language: OcrLanguage::Latin,
                ort_dylib: Some(PathBuf::from("/usr/lib/libonnxruntime.so")),
            }
        );
    }

    #[test]
    fn empty_optional_values_count_as_unset() {
        let config = config(&[
            ("DATABASE_URL", DB),
            ("MEILI_MASTER_KEY", ""),
            ("INBOX_DIR", ""),
        ])
        .unwrap();
        assert_eq!(config.meili_master_key, None);
        assert_eq!(config.inbox_dir, None);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let cases = [
            ("DATABASE_URL", "mysql://x"),
            ("MEILI_URL", "localhost:7700"),
            ("BIND_ADDR", "localhost"),
            ("MAX_UPLOAD_BYTES", "0"),
            ("MAX_UPLOAD_BYTES", "-5"),
            ("MAX_UPLOAD_BYTES", "lots"),
            ("INBOX_POLL_SECS", "0"),
            ("OCR_LANGUAGE", "klingon"),
            ("PUBLIC_BASE_URL", "records.example.com"),
            ("MCP_MAX_BODY_BYTES", "0"),
            ("QUERY_TIMEOUT_SECS", "0"),
            ("QUERY_MAX_ROWS", "none"),
            ("QUERY_ROLE", "reader; DROP TABLE x"),
            ("QUERY_ROLE", "Reader"),
        ];
        for (key, value) in cases {
            let mut vars = vec![("DATABASE_URL", DB)];
            vars.push((key, value));
            match config(&vars) {
                Err(ConfigError::Invalid { key: k, .. }) => assert_eq!(k, key, "{key}={value}"),
                other => panic!("{key}={value}: expected Invalid, got {other:?}"),
            }
        }
    }

    #[test]
    fn ui_basic_auth_needs_both_user_and_password() {
        assert_eq!(config(&[("DATABASE_URL", DB)]).unwrap().ui_basic_auth, None);
        let both = config(&[
            ("DATABASE_URL", DB),
            ("UI_BASIC_AUTH_USER", "operator"),
            ("UI_BASIC_AUTH_PASSWORD", "correct horse"),
        ])
        .unwrap();
        assert_eq!(
            both.ui_basic_auth,
            Some(BasicCredentials::new("operator", "correct horse"))
        );
        assert!(!format!("{both:?}").contains("correct horse"));
        for (key, value) in [
            ("UI_BASIC_AUTH_USER", "operator"),
            ("UI_BASIC_AUTH_PASSWORD", "correct horse"),
        ] {
            assert!(
                matches!(
                    config(&[("DATABASE_URL", DB), (key, value)]),
                    Err(ConfigError::Invalid { .. })
                ),
                "only {key} set"
            );
        }
        assert!(
            config(&[
                ("DATABASE_URL", DB),
                ("UI_BASIC_AUTH_USER", "a:b"),
                ("UI_BASIC_AUTH_PASSWORD", "x"),
            ])
            .is_err(),
            "a colon cannot be part of a basic-auth user name"
        );
    }

    #[test]
    fn debug_output_redacts_secrets() {
        let config = config(&[("DATABASE_URL", DB), ("MEILI_MASTER_KEY", "topsecret")]).unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains("s3cret"), "{debug}");
        assert!(!debug.contains("topsecret"), "{debug}");
        assert!(debug.contains("postgres://app:<redacted>@db.example.com:5432/app"));
    }

    #[test]
    fn redaction_leaves_urls_without_password_alone() {
        for url in [
            "postgres://db.example.com/app",
            "postgres://app@db.example.com/app",
            "postgres://db.example.com/app?user=a@b",
            "not a url",
        ] {
            assert_eq!(redact_url_password(url), url);
        }
    }
}

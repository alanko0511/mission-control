//! Where the server is and which token to send.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result};

/// A bearer token. `Debug` and `Display` never show it; the only way to
/// read it is [`Token::expose`], used for the `Authorization` header.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn new(raw: &str) -> Option<Self> {
        let token = raw.trim();
        (!token.is_empty()).then(|| Token(token.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Base URL without a trailing slash.
    pub endpoint: String,
    pub token: Token,
}

/// Settings given on the command line (they win over everything else).
#[derive(Debug, Default)]
pub struct Flags {
    pub endpoint: Option<String>,
    pub token_file: Option<PathBuf>,
}

/// The config file's keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    endpoint: Option<String>,
    token: Option<String>,
    token_file: Option<PathBuf>,
}

impl Config {
    /// Resolve the endpoint and the token: flags, then environment, then
    /// the config file (read only if something is still missing).
    pub fn load(flags: &Flags) -> Result<Self> {
        let path = config_path();
        let cell = std::cell::OnceCell::new();
        let file = || -> Result<Option<&File>> {
            if cell.get().is_none() {
                let _ = cell.set(read_file(path.as_ref())?);
            }
            Ok(cell.get().and_then(Option::as_ref))
        };
        let where_ = path
            .as_ref()
            .map(|p| p.path.display().to_string())
            .unwrap_or_else(|| "the config file".into());

        let endpoint = match flags.endpoint.clone().or_else(|| env("MC_ENDPOINT")) {
            Some(endpoint) => endpoint,
            None => file()?.and_then(|f| f.endpoint.clone()).ok_or_else(|| {
                Error::config(format!(
                    "no endpoint: pass --endpoint, set MC_ENDPOINT or set endpoint in {where_}"
                ))
            })?,
        };
        let endpoint = endpoint_url(&endpoint)?;

        let token = if let Some(path) = &flags.token_file {
            read_token(path)?
        } else if let Some(token) = env("MC_TOKEN") {
            Token::new(&token).ok_or_else(|| Error::config("MC_TOKEN is blank"))?
        } else if let Some(path) = env("MC_TOKEN_FILE") {
            read_token(Path::new(&path))?
        } else {
            let missing = || {
                Error::config(format!(
                    "no token: pass --token-file, set MC_TOKEN or MC_TOKEN_FILE, \
                     or set token or token_file in {where_}"
                ))
            };
            let file = file()?.ok_or_else(missing)?;
            if let Some(token) = &file.token {
                Token::new(token)
                    .ok_or_else(|| Error::config(format!("token in {where_} is blank")))?
            } else if let Some(token_file) = &file.token_file {
                let base = path.as_ref().and_then(|p| p.path.parent());
                read_token(
                    &base
                        .map(|b| b.join(token_file))
                        .unwrap_or(token_file.clone()),
                )?
            } else {
                return Err(missing());
            }
        };
        Ok(Config { endpoint, token })
    }
}

/// An environment variable; unset and empty are the same.
fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

struct ConfigPath {
    path: PathBuf,
    /// Named by `MC_CONFIG`: it must exist.
    explicit: bool,
}

/// `$MC_CONFIG`, else `$XDG_CONFIG_HOME/mc/config.toml`, else
/// `$HOME/.config/mc/config.toml`.
fn config_path() -> Option<ConfigPath> {
    if let Some(path) = std::env::var_os("MC_CONFIG").filter(|p| !p.is_empty()) {
        return Some(ConfigPath {
            path: path.into(),
            explicit: true,
        });
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|p| !p.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    Some(ConfigPath {
        path: base.join("mc").join("config.toml"),
        explicit: false,
    })
}

fn read_file(path: Option<&ConfigPath>) -> Result<Option<File>> {
    let Some(ConfigPath { path, explicit }) = path else {
        return Ok(None);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !explicit => return Ok(None),
        Err(e) => {
            return Err(Error::config(format!(
                "cannot read config file {}: {e}",
                path.display()
            )));
        }
    };
    // The parser's own Display quotes the offending line, which may hold
    // the token: report only its message and the line number.
    toml::from_str(&text).map(Some).map_err(|e| {
        let line = e
            .span()
            .map(|span| text[..span.start.min(text.len())].lines().count().max(1));
        let at = line.map(|l| format!(" (line {l})")).unwrap_or_default();
        Error::config(format!(
            "invalid config file {}{at}: {}",
            path.display(),
            e.message().trim()
        ))
    })
}

/// The token in `path`, surrounding whitespace removed.
fn read_token(path: &Path) -> Result<Token> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::config(format!("cannot read token file {}: {e}", path.display())))?;
    Token::new(&text)
        .ok_or_else(|| Error::config(format!("token file {} is empty", path.display())))
}
/// A base URL: `http://` or `https://`, no trailing slash.
fn endpoint_url(raw: &str) -> Result<String> {
    let url = raw.trim().trim_end_matches('/');
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    match host {
        Some(host) if !host.is_empty() => Ok(url.to_owned()),
        _ => Err(Error::config(format!(
            "endpoint {url:?} is not a base URL like https://mc.example.com (http:// or https://)"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_redacted_in_debug_and_display() {
        let config = Config {
            endpoint: "https://mc.example.com".into(),
            token: Token::new("  mc_secret_value \n").unwrap(),
        };
        assert_eq!(config.token.expose(), "mc_secret_value");
        for shown in [format!("{config:?}"), format!("{}", config.token)] {
            assert!(!shown.contains("mc_secret_value"), "{shown}");
            assert!(shown.contains("redacted"), "{shown}");
        }
        assert!(Token::new(" \n").is_none());
    }
}

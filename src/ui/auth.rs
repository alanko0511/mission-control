//! Optional HTTP basic auth for the web UI (`UI_BASIC_AUTH_USER` and
//! `UI_BASIC_AUTH_PASSWORD`).

use std::fmt;

use axum::http::HeaderValue;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use subtle::ConstantTimeEq;

use crate::digest;

/// The one user name and password the UI accepts.
#[derive(Clone, PartialEq, Eq)]
pub struct BasicCredentials {
    user: String,
    password: String,
}

impl BasicCredentials {
    pub fn new(user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            password: password.into(),
        }
    }

    /// Whether an `Authorization: Basic ...` header value carries these
    /// credentials. Both parts are compared as SHA-256 digests in constant
    /// time, so neither their content nor their length leaks via timing.
    pub fn accepts(&self, authorization: Option<&HeaderValue>) -> bool {
        let Some((user, password)) = authorization.and_then(decode) else {
            return false;
        };
        let same = |a: &str, b: &str| {
            digest::sha256_hex(a.as_bytes())
                .as_bytes()
                .ct_eq(digest::sha256_hex(b.as_bytes()).as_bytes())
        };
        (same(&user, &self.user) & same(&password, &self.password)).into()
    }
}

/// `Basic base64(user:password)` into its parts.
fn decode(value: &HeaderValue) -> Option<(String, String)> {
    let (scheme, encoded) = value.to_str().ok()?.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_owned(), password.to_owned()))
}

impl fmt::Debug for BasicCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicCredentials")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

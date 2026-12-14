//! Per-bot bearer tokens: generation, hashing and storage.
//!
//! A token is `mc_` followed by 32 random bytes in hex. Only its SHA-256 is
//! stored; with 256 bits of entropy a fast hash is enough (no password KDF).

use sha2::{Digest, Sha256};
use sqlx::PgPool;

const PREFIX: &str = "mc_";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, clap::ValueEnum)]
pub enum Scope {
    Read,
    Write,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CreateTokenError {
    #[error("an active token named {0:?} already exists; revoke it first")]
    NameTaken(String),
    #[error("token name must not be empty")]
    EmptyName,
    #[error("at least one scope is required")]
    NoScopes,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Generate a new random token (plaintext, shown once).
pub fn generate() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("operating system random number generator failed");
    format!("{PREFIX}{}", hex(&bytes))
}

/// The value stored in `api_tokens.token_hash` for `token`.
pub fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// Create a token for the bot `name` and return its plaintext. Only the hash
/// is stored, so the plaintext cannot be recovered later.
pub async fn create(
    pool: &PgPool,
    name: &str,
    scopes: &[Scope],
) -> Result<String, CreateTokenError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CreateTokenError::EmptyName);
    }
    if scopes.is_empty() {
        return Err(CreateTokenError::NoScopes);
    }
    let mut scopes: Vec<&str> = scopes.iter().map(|scope| scope.as_str()).collect();
    scopes.sort_unstable();
    scopes.dedup();

    let token = generate();
    let inserted =
        sqlx::query("INSERT INTO api_tokens (name, token_hash, scopes) VALUES ($1, $2, $3)")
            .bind(name)
            .bind(hash(&token))
            .bind(&scopes)
            .execute(pool)
            .await;
    match inserted {
        Ok(_) => Ok(token),
        Err(sqlx::Error::Database(e)) if e.constraint() == Some("api_tokens_active_name_idx") => {
            Err(CreateTokenError::NameTaken(name.to_owned()))
        }
        Err(e) => Err(e.into()),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_prefixed_random_hex() {
        let a = generate();
        let b = generate();
        assert_ne!(a, b);
        let body = a.strip_prefix("mc_").expect("prefix");
        assert_eq!(body.len(), 64);
        assert!(
            body.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn hash_is_lowercase_hex_sha256() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let token = generate();
        assert_eq!(hash(&token), hash(&token));
        assert_ne!(hash(&token), token);
    }
}

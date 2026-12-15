//! Per-bot bearer tokens: generation, hashing, verification and revocation.
//!
//! A token is `mc_` followed by 32 random bytes in hex. Only its SHA-256 is
//! stored; with 256 bits of entropy a fast hash is enough (no password KDF),
//! and looking a token up by its hash leaks nothing useful through timing.

use sqlx::PgPool;

use crate::digest;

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

    fn parse(value: &str) -> Option<Scope> {
        match value {
            "read" => Some(Scope::Read),
            "write" => Some(Scope::Write),
            _ => None,
        }
    }
}

/// An authenticated bot: the owner of a valid, unrevoked token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bot {
    pub token_id: i64,
    pub name: String,
    pub scopes: Vec<Scope>,
}

impl Bot {
    pub fn has(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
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
    #[error("cannot generate a token: {0}")]
    Random(#[from] getrandom::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Generate a new random token (plaintext, shown once). Fails only if the
/// operating system's random number generator does.
pub fn generate() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    let mut token = String::from(PREFIX);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    Ok(token)
}

/// The value stored in `api_tokens.token_hash` for `token`.
pub fn hash(token: &str) -> String {
    digest::sha256_hex(token.as_bytes())
}

/// True if `token` has the shape [`generate`] produces. Checked before any
/// database lookup.
fn well_formed(token: &str) -> bool {
    token.strip_prefix(PREFIX).is_some_and(|body| {
        body.len() == 64 && body.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    })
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

    let token = generate()?;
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

/// Look up an unrevoked token and record its use (`last_used_at`).
/// Returns `None` for unknown, malformed or revoked tokens.
pub async fn verify(pool: &PgPool, token: &str) -> Result<Option<Bot>, sqlx::Error> {
    if !well_formed(token) {
        return Ok(None);
    }
    let row: Option<(i64, String, Vec<String>)> = sqlx::query_as(
        "UPDATE api_tokens SET last_used_at = now()
         WHERE token_hash = $1 AND revoked_at IS NULL
         RETURNING id, name, scopes",
    )
    .bind(hash(token))
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(token_id, name, scopes)| Bot {
        token_id,
        name,
        scopes: scopes.iter().filter_map(|s| Scope::parse(s)).collect(),
    }))
}

/// Revoke the active token of bot `name`. Returns false if it had none.
pub async fn revoke(pool: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    let revoked = sqlx::query(
        "UPDATE api_tokens SET revoked_at = now() WHERE name = $1 AND revoked_at IS NULL",
    )
    .bind(name.trim())
    .execute(pool)
    .await?;
    Ok(revoked.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_prefixed_random_hex() {
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert_ne!(a, b);
        assert!(well_formed(&a), "{a}");
        assert_eq!(a.len(), 3 + 64);
    }

    #[test]
    fn hash_is_lowercase_hex_sha256() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let token = generate().unwrap();
        assert_eq!(hash(&token), hash(&token));
        assert_ne!(hash(&token), token);
    }

    #[test]
    fn malformed_tokens_are_rejected_before_lookup() {
        let good = generate().unwrap();
        for bad in [
            "",
            "mc_",
            &good[3..],
            &good.to_uppercase(),
            &format!("{good}0"),
            &good.replace("mc_", "xx_"),
        ] {
            assert!(!well_formed(bad), "{bad}");
        }
    }

    #[test]
    fn scopes_round_trip() {
        for scope in [Scope::Read, Scope::Write] {
            assert_eq!(Scope::parse(scope.as_str()), Some(scope));
        }
        assert_eq!(Scope::parse("admin"), None);
    }
}

//! SHA-256 helpers shared by the originals store and bot tokens.

use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of `bytes` (64 characters).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// True for a lowercase hex SHA-256 as produced by [`sha256_hex`].
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(is_sha256_hex(&sha256_hex(b"")));
    }

    #[test]
    fn rejects_non_canonical_hashes() {
        let upper = sha256_hex(b"abc").to_uppercase();
        for bad in ["", "abc", upper.as_str(), &"g".repeat(64), &"a".repeat(65)] {
            assert!(!is_sha256_hex(bad), "{bad}");
        }
    }
}

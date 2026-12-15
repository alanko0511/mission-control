//! Content-addressed store for original files under `ORIGINALS_DIR`.
//!
//! Layout: `<first two hex chars>/<sha256>`, for example `3f/3fa9…e1`.
//! The path depends on the content only (the MIME type and original name
//! live in `documents`), so the same bytes uploaded under different names
//! always land on one file. The path (relative to the root) is the
//! `file_ref` stored in `documents`; older refs with an extension
//! (`3f/3fa9…e1.pdf`) stay valid. Writes are atomic (temp file in `.tmp/`, fsync,
//! rename) and idempotent: storing the same bytes twice is a no-op.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::digest;

const TMP_DIR: &str = ".tmp";

#[derive(Debug, Clone)]
pub struct OriginalsStore {
    root: PathBuf,
}

impl OriginalsStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Store `bytes` (whose SHA-256 is `sha256`) and return its `file_ref`.
    /// Blocking: call from `spawn_blocking`.
    pub fn put(&self, sha256: &str, bytes: &[u8]) -> io::Result<String> {
        let shard = shard(sha256)?;
        let file_ref = format!("{shard}/{sha256}");
        let dir = self.root.join(shard);
        let target = dir.join(sha256);
        if target.is_file() {
            return Ok(file_ref);
        }
        fs::create_dir_all(&dir)?;
        let tmp_dir = self.root.join(TMP_DIR);
        fs::create_dir_all(&tmp_dir)?;

        // Same filesystem as the target, so the rename below is atomic.
        let tmp = tmp_dir.join(format!("{sha256}.{}", random_suffix()?));
        let written = (|| {
            let mut file = File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, &target)?;
            // Persist the directory entry too (not supported everywhere).
            if let Ok(dir) = File::open(&dir) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.map(|()| file_ref)
    }

    /// Absolute path of a stored original. Rejects refs that could escape
    /// the store (absolute paths, `..`).
    pub fn path(&self, file_ref: &str) -> io::Result<PathBuf> {
        let relative = Path::new(file_ref);
        let safe = !file_ref.is_empty()
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)));
        if !safe {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid file reference {file_ref:?}"),
            ));
        }
        Ok(self.root.join(relative))
    }

    /// Remove a stored original. Returns `false` if it was already gone.
    /// Refs that could escape the store are rejected like in [`Self::path`].
    pub async fn remove(&self, file_ref: &str) -> io::Result<bool> {
        match tokio::fs::remove_file(self.path(file_ref)?).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// The shard directory (`<aa>`, the first two hex characters) of a valid
/// lowercase hex SHA-256; the file ref is `<aa>/<sha256>`.
fn shard(sha256: &str) -> io::Result<&str> {
    match sha256.get(..2) {
        Some(shard) if digest::is_sha256_hex(sha256) => Ok(shard),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a lowercase hex SHA-256",
        )),
    }
}

/// 16 random hex characters for a temp file name.
fn random_suffix() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_refs_are_sharded_by_hash() {
        let dir = tempfile::tempdir().unwrap();
        let store = OriginalsStore::new(dir.path());
        let sha = digest::sha256_hex(b"x");
        let file_ref = store.put(&sha, b"x").unwrap();
        assert_eq!(file_ref, format!("{}/{sha}", &sha[..2]));
        assert!(dir.path().join(&sha[..2]).join(&sha).is_file());
    }

    #[test]
    fn put_rejects_a_malformed_digest() {
        let dir = tempfile::tempdir().unwrap();
        let store = OriginalsStore::new(dir.path());
        let upper = digest::sha256_hex(b"x").to_uppercase();
        for bad in ["", "a", "ABC", upper.as_str(), "../../etc/passwd"] {
            let error = store.put(bad, b"x").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
            assert_eq!(error.to_string(), "not a lowercase hex SHA-256");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn put_writes_once_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = OriginalsStore::new(dir.path());
        let bytes = b"%PDF-1.4 example";
        let sha = digest::sha256_hex(bytes);

        let first = store.put(&sha, bytes).unwrap();
        let path = store.path(&first).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let second = store.put(&sha, bytes).unwrap();
        assert_eq!(first, second);
        // No temp files left behind.
        assert_eq!(fs::read_dir(dir.path().join(TMP_DIR)).unwrap().count(), 0);
    }

    #[test]
    fn path_rejects_escapes() {
        let store = OriginalsStore::new("/srv/originals");
        assert_eq!(
            store.path("ab/abc.pdf").unwrap(),
            PathBuf::from("/srv/originals/ab/abc.pdf")
        );
        for bad in ["", "/etc/passwd", "../secret", "ab/../../x", "./ab/x"] {
            assert!(store.path(bad).is_err(), "{bad}");
        }
    }
}

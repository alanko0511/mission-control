//! Content-addressed store for original files under `ORIGINALS_DIR`.
//!
//! Layout: `<first two hex chars>/<sha256>.<ext>`, for example
//! `3f/3fa9…e1.pdf`. The path (relative to the root) is the `file_ref`
//! stored in `documents`. Writes are atomic (temp file in `.tmp/`, fsync,
//! rename) and idempotent: storing the same bytes twice is a no-op.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use crate::digest;

const TMP_DIR: &str = ".tmp";
const MAX_EXTENSION_LEN: usize = 10;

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
    pub fn put(&self, sha256: &str, filename: &str, bytes: &[u8]) -> io::Result<String> {
        let file_ref = file_ref(sha256, filename)?;
        let target = self.root.join(&file_ref);
        if target.is_file() {
            return Ok(file_ref);
        }
        let dir = target.parent().expect("file_ref has a directory");
        fs::create_dir_all(dir)?;
        let tmp_dir = self.root.join(TMP_DIR);
        fs::create_dir_all(&tmp_dir)?;

        // Same filesystem as the target, so the rename below is atomic.
        let tmp = tmp_dir.join(format!("{sha256}.{}", random_suffix()));
        let written = (|| {
            let mut file = File::create(&tmp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, &target)?;
            // Persist the directory entry too (not supported everywhere).
            if let Ok(dir) = File::open(dir) {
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
}

/// `<aa>/<sha256>.<ext>` for a valid lowercase hex SHA-256.
fn file_ref(sha256: &str, filename: &str) -> io::Result<String> {
    if !digest::is_sha256_hex(sha256) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a lowercase hex SHA-256",
        ));
    }
    let shard = &sha256[..2];
    Ok(match extension(filename) {
        Some(ext) => format!("{shard}/{sha256}.{ext}"),
        None => format!("{shard}/{sha256}"),
    })
}

/// Lowercase ASCII alphanumeric extension of `filename`, if it has a sane one.
fn extension(filename: &str) -> Option<String> {
    let ext = Path::new(filename).extension()?.to_str()?;
    (!ext.is_empty()
        && ext.len() <= MAX_EXTENSION_LEN
        && ext.bytes().all(|c| c.is_ascii_alphanumeric()))
    .then(|| ext.to_ascii_lowercase())
}

fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("operating system random number generator failed");
    digest::sha256_hex(&bytes)[..16].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_refs_are_sharded_by_hash_with_a_clean_extension() {
        let sha = digest::sha256_hex(b"x");
        let shard = &sha[..2];
        assert_eq!(
            file_ref(&sha, "Scan 01.PDF").unwrap(),
            format!("{shard}/{sha}.pdf")
        );
        for odd in [
            "noext",
            "archive.",
            "weird.p df",
            "x.verylongextension",
            ".hidden",
        ] {
            assert_eq!(
                file_ref(&sha, odd).unwrap(),
                format!("{shard}/{sha}"),
                "{odd}"
            );
        }
        assert!(file_ref("ABC", "a.pdf").is_err());
    }

    #[test]
    fn put_writes_once_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = OriginalsStore::new(dir.path());
        let bytes = b"%PDF-1.4 example";
        let sha = digest::sha256_hex(bytes);

        let first = store.put(&sha, "statement.pdf", bytes).unwrap();
        let path = store.path(&first).unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let second = store.put(&sha, "statement.pdf", bytes).unwrap();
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

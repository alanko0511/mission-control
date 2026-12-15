//! `mc download`: stream an original to a file (or stdout), hashing as it
//! goes, and keep it only if its SHA-256 matches `X-Content-SHA256`.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::exit::Exit;
use crate::upload::hex;

/// Where the bytes go.
pub enum Target {
    /// `--out -`.
    Stdout,
    /// A file path, or a directory to put the server's file name in.
    Path(PathBuf),
}

impl Target {
    /// `--out`, defaulting to the current directory.
    pub fn new(out: Option<&Path>) -> Self {
        match out {
            Some(path) if path.as_os_str() == "-" => Target::Stdout,
            Some(path) => Target::Path(path.to_owned()),
            None => Target::Path(PathBuf::from(".")),
        }
    }
}

/// What the server sent with the bytes.
pub struct Meta {
    pub id: i64,
    pub filename: String,
    pub mime: Option<String>,
    /// Lowercase hex, if the server sent one.
    pub sha256: Option<String>,
}

/// Write `body` to `target`; returns the JSON to print (`None` for stdout).
pub fn save(meta: &Meta, body: impl Read, target: &Target, force: bool) -> Result<Option<Value>> {
    let expected = meta.sha256.as_deref().map(str::to_ascii_lowercase);
    match target {
        Target::Stdout => {
            let mut stdout = std::io::stdout().lock();
            let (size, sha256) = copy(body, &mut stdout)?;
            stdout.flush().map_err(write_error)?;
            verify(expected.as_deref(), &sha256, size, None)?;
            Ok(None)
        }
        Target::Path(path) => {
            let path = if path.is_dir() {
                path.join(&meta.filename)
            } else {
                path.clone()
            };
            if !force && path.exists() {
                return Err(Error::usage(format!(
                    "{} already exists; pass --force to overwrite it",
                    path.display()
                )));
            }
            let partial = partial_path(&path);
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
                .map_err(|e| Error::other(format!("cannot create {}: {e}", partial.display())))?;
            let copied = copy(body, &mut file).and_then(|copied| {
                file.sync_all().map_err(write_error)?;
                Ok(copied)
            });
            drop(file);
            let checked = copied.and_then(|(size, sha256)| {
                verify(expected.as_deref(), &sha256, size, Some(&partial))?;
                Ok((size, sha256))
            });
            let (size, sha256) = match checked {
                Ok(done) => done,
                Err(e) => {
                    let _ = std::fs::remove_file(&partial);
                    return Err(e);
                }
            };
            if !force && path.exists() {
                let _ = std::fs::remove_file(&partial);
                return Err(Error::usage(format!(
                    "{} appeared while downloading; pass --force to overwrite it",
                    path.display()
                )));
            }
            std::fs::rename(&partial, &path).map_err(|e| {
                let _ = std::fs::remove_file(&partial);
                Error::other(format!("cannot write {}: {e}", path.display()))
            })?;
            let path = path.canonicalize().unwrap_or(path);
            Ok(Some(json!({
                "id": meta.id,
                "path": path,
                "filename": meta.filename,
                "mime": meta.mime,
                "size_bytes": size,
                "sha256": sha256,
            })))
        }
    }
}

/// A hidden sibling of `path` for the bytes in flight.
fn partial_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.mc-partial-{}", std::process::id()))
}

/// Copy everything, returning the byte count and the hex SHA-256.
fn copy(mut body: impl Read, out: &mut impl Write) -> Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Error::new(
                    Exit::Network,
                    format!("download interrupted: {e}"),
                ));
            }
        };
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(write_error)?;
        size += n as u64;
    }
    Ok((size, hex(&hasher.finalize())))
}

fn verify(expected: Option<&str>, actual: &str, size: u64, partial: Option<&Path>) -> Result<()> {
    let removed = if partial.is_some() {
        "; the partial file was deleted"
    } else {
        "; the bytes written to stdout are not trustworthy"
    };
    match expected {
        Some(expected) if expected == actual => Ok(()),
        Some(expected) => Err(Error::new(
            Exit::Checksum,
            format!(
                "SHA-256 mismatch: the server announced {expected}, the {size} bytes \
                 received hash to {actual}{removed}"
            ),
        )),
        None => Err(Error::new(
            Exit::Checksum,
            format!(
                "the server sent no X-Content-SHA256, so the SHA-256 cannot be checked{removed}"
            ),
        )),
    }
}

fn write_error(e: std::io::Error) -> Error {
    Error::other(format!("cannot write the download: {e}"))
}

/// The file name from a `Content-Disposition` header, made safe to use
/// as a single path component; `document-<id>` if there is none.
pub fn filename(disposition: Option<&str>, id: i64) -> String {
    disposition
        .and_then(raw_filename)
        .and_then(|name| sanitize(&name))
        .unwrap_or_else(|| format!("document-{id}"))
}

/// `filename*=UTF-8''...` (preferred) or `filename="..."`.
fn raw_filename(header: &str) -> Option<String> {
    let params: Vec<(String, String)> = header
        .split(';')
        .skip(1)
        .filter_map(|param| {
            let (key, value) = param.split_once('=')?;
            Some((key.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect();
    let extended = params
        .iter()
        .find(|(k, _)| k == "filename*")
        .and_then(|(_, v)| {
            let (charset, rest) = v.split_once('\'')?;
            let (_, encoded) = rest.split_once('\'')?;
            charset
                .eq_ignore_ascii_case("utf-8")
                .then(|| percent_decode(encoded))
                .flatten()
        });
    extended.or_else(|| {
        params.iter().find(|(k, _)| k == "filename").map(|(_, v)| {
            let v = v
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(v);
            v.replace("\\\"", "\"").replace("\\\\", "\\")
        })
    })
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The last path component of `name`, without control characters, not
/// hidden, not `.` or `..`, at most 200 bytes.
fn sanitize(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut clean: String = last
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == ':' { '_' } else { c })
        .collect();
    clean = clean.trim().trim_end_matches(['.', ' ']).to_owned();
    if clean.is_empty() || clean.chars().all(|c| c == '.') {
        return None;
    }
    if clean.starts_with('.') {
        clean.replace_range(..1, "_");
    }
    while clean.len() > 200 {
        clean.pop();
    }
    Some(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_reduced_to_one_safe_component() {
        let cases = [
            ("attachment; filename=\"bill.pdf\"", "bill.pdf"),
            (
                "attachment; filename=\"Relev_ _mars_.pdf\"; filename*=UTF-8''Relev%C3%A9%20%22mars%22.pdf",
                "Relevé \"mars\".pdf",
            ),
            ("attachment; filename=\"/etc/passwd\"", "passwd"),
            ("attachment; filename=\"a\\\\..\\\\b.txt\"", "b.txt"),
            ("attachment; filename=\"C:evil.txt\"", "C_evil.txt"),
            ("attachment; filename=\"bad\u{7}name.txt\"", "badname.txt"),
            ("attachment; filename=\"trailing. . \"", "trailing"),
            ("attachment; filename=\"...\"", "document-3"),
            ("attachment; filename*=UTF-8''%ZZ", "document-3"),
            ("inline", "document-3"),
        ];
        for (header, expected) in cases {
            assert_eq!(filename(Some(header), 3), expected, "{header}");
        }
        assert_eq!(filename(None, 3), "document-3");
        let long = format!("attachment; filename=\"{}.pdf\"", "é".repeat(150));
        assert!(filename(Some(&long), 3).len() <= 200);
    }
}

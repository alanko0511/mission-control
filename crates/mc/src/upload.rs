//! `mc upload`: the multipart form of `POST /api/v1/documents`, or with
//! `--dry-run` a description of it.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::cli::{UploadArgs, join_tags};
use crate::error::{Error, Result};

/// One amount on the document, as the server's `amounts` field wants it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Amount {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub amount: String,
    pub currency: String,
}

/// `AMT[:CUR[:LABEL]]`, the currency defaulting to `default_currency`.
pub fn parse_amount(value: &str, default_currency: Option<&str>) -> Result<Amount> {
    let mut parts = value.splitn(3, ':');
    let amount = parts.next().unwrap_or_default().trim();
    crate::cli::decimal(amount).map_err(|e| Error::usage(format!("--amount {value:?}: {e}")))?;
    let currency = parts
        .next()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .or(default_currency)
        .ok_or_else(|| {
            Error::usage(format!(
                "--amount {value:?} has no currency: write AMT:CUR (e.g. 61.20:CAD) or pass --currency"
            ))
        })?;
    let currency =
        currency_code(currency).map_err(|e| Error::usage(format!("--amount {value:?}: {e}")))?;
    let label = parts
        .next()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned);
    Ok(Amount {
        label,
        amount: amount.to_owned(),
        currency,
    })
}

/// An ISO 4217 code, uppercased.
pub fn currency_code(value: &str) -> std::result::Result<String, String> {
    let code = value.trim().to_ascii_uppercase();
    if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(code)
    } else {
        Err(format!(
            "currency {value:?} is not a 3-letter code like CAD"
        ))
    }
}

/// A validated upload, ready to send or to show.
pub struct Prepared {
    pub filename: String,
    pub bytes: Vec<u8>,
    /// Text fields in form order; `amounts` holds a JSON array.
    pub fields: Vec<(&'static str, String)>,
    pub amounts: Vec<Amount>,
}

impl Prepared {
    pub fn new(args: &UploadArgs) -> Result<Self> {
        let amounts = args
            .amount
            .iter()
            .map(|a| parse_amount(a, args.currency.as_deref()))
            .collect::<Result<Vec<_>>>()?;
        let bytes = std::fs::read(&args.file)
            .map_err(|e| Error::usage(format!("cannot read {}: {e}", args.file.display())))?;
        let filename = file_name(&args.file)?;
        let mut fields = vec![("description", args.description.clone())];
        let optional = [
            ("title", args.title.clone()),
            ("doc_type", args.doc_type.clone()),
            ("doc_date", args.doc_date.clone()),
            ("correspondent", args.correspondent.clone()),
            ("tags", join_tags(&args.tags)),
        ];
        fields.extend(optional.into_iter().filter_map(|(k, v)| Some((k, v?))));
        if !amounts.is_empty() {
            let encoded = serde_json::to_string(&amounts)
                .map_err(|e| Error::other(format!("cannot encode --amount: {e}")))?;
            fields.push(("amounts", encoded));
        }
        Ok(Self {
            filename,
            bytes,
            fields,
            amounts,
        })
    }

    /// What `--dry-run` prints.
    pub fn describe(&self) -> Value {
        let mut fields = serde_json::Map::new();
        for (key, value) in &self.fields {
            let value = if *key == "amounts" {
                json!(self.amounts)
            } else {
                json!(value)
            };
            fields.insert((*key).to_owned(), value);
        }
        json!({
            "dry_run": true,
            "method": "POST",
            "path": "/api/v1/documents",
            "file": {
                "name": self.filename,
                "size_bytes": self.bytes.len(),
                "sha256": hex(&Sha256::digest(&self.bytes)),
            },
            "fields": fields,
        })
    }

    /// The `multipart/form-data` body and its boundary.
    pub fn multipart(&self) -> (String, Vec<u8>) {
        let mut boundary = format!("mc-{}", &hex(&Sha256::digest(&self.bytes))[..32]);
        while self.contains(&boundary) {
            boundary.push('x');
        }
        let mut body = Vec::with_capacity(self.bytes.len() + 1024);
        for (name, value) in &self.fields {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\
                     Content-Type: text/plain; charset=utf-8\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        let filename: String = self
            .filename
            .chars()
            .map(|c| {
                if matches!(c, '"' | '\\' | '\r' | '\n') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
                 filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&self.bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        (boundary, body)
    }

    fn contains(&self, boundary: &str) -> bool {
        let needle = boundary.as_bytes();
        self.bytes.windows(needle.len()).any(|w| w == needle)
            || self.fields.iter().any(|(_, v)| v.contains(boundary))
    }
}

fn file_name(path: &Path) -> Result<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Error::usage(format!("{} is not a file", path.display())))
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

//! `mc upload`: the multipart form of `POST /api/v1/documents`, or with
//! `--dry-run` a description of it.

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use mc_rules::NewAmount;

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

/// `--amount AMT[:CUR[:LABEL]]` split into its parts, trimmed, not yet
/// checked; the currency defaults to `--currency`.
struct Given<'a> {
    label: Option<&'a str>,
    amount: &'a str,
    currency: Option<&'a str>,
}

impl<'a> Given<'a> {
    fn parse(value: &'a str, default_currency: Option<&'a str>) -> Self {
        let mut parts = value.splitn(3, ':').map(str::trim);
        let amount = parts.next().unwrap_or_default();
        let currency = parts.next().filter(|c| !c.is_empty()).or(default_currency);
        let label = parts.next().filter(|l| !l.is_empty());
        Self {
            label,
            amount,
            currency,
        }
    }
}

/// The server's rules for a new document (`mc_rules::check_new_document`):
/// every problem, in the server's order and words, as one rule error with
/// the first problem's code. Returns the trimmed description and the
/// amounts to send.
fn check_document(args: &UploadArgs) -> Result<(String, Vec<Amount>)> {
    let given: Vec<Given> = args
        .amount
        .iter()
        .map(|a| Given::parse(a, args.currency.as_deref()))
        .collect();
    let checked: Vec<NewAmount> = given
        .iter()
        .map(|g| NewAmount {
            label: g.label,
            amount: g.amount,
            currency: g.currency,
        })
        .collect();
    let problems = mc_rules::check_new_document(
        args.description.as_deref(),
        args.doc_type.as_deref(),
        &checked,
    );
    if let Some(first) = problems.first() {
        return Err(Error::rule(first.code(), mc_rules::message(&problems)));
    }
    let description = args.description.as_deref().unwrap_or_default().trim();
    let amounts = given
        .iter()
        .map(|g| Amount {
            label: g.label.map(str::to_owned),
            amount: g.amount.to_owned(),
            currency: g
                .currency
                .and_then(mc_rules::currency_code)
                .unwrap_or_default(),
        })
        .collect();
    Ok((description.to_owned(), amounts))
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
        let (description, amounts) = check_document(args)?;
        let bytes = std::fs::read(&args.file)
            .map_err(|e| Error::usage(format!("cannot read {}: {e}", args.file.display())))?;
        let filename = file_name(&args.file)?;
        let mut fields = vec![("description", description)];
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

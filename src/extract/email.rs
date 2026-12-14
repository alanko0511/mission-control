//! Email messages (RFC 5322, `.eml`): detection and text extraction with
//! mail-parser (MIME, encoded words, charsets and transfer encodings).

use mail_parser::{Address, MessageParser, MimeHeaders};

use super::ExtractError;

/// Only this much of a file is looked at when sniffing for a header block.
const SNIFF_LIMIT: usize = 64 * 1024;

/// Header names that mark a mail header block (lowercase).
const KNOWN_HEADERS: [&str; 22] = [
    "from",
    "to",
    "cc",
    "bcc",
    "subject",
    "date",
    "received",
    "message-id",
    "mime-version",
    "return-path",
    "delivered-to",
    "reply-to",
    "sender",
    "in-reply-to",
    "references",
    "content-type",
    "content-transfer-encoding",
    "dkim-signature",
    "authentication-results",
    "x-mailer",
    "user-agent",
    "list-id",
];

/// Headers that a note with a "Subject:" line would not have.
const STRONG_HEADERS: [&str; 7] = [
    "from",
    "received",
    "message-id",
    "mime-version",
    "return-path",
    "delivered-to",
    "dkim-signature",
];

/// True if `bytes` start with an RFC 5322 header block: only `Name: value`
/// lines (and folded continuation lines), ended by a blank line, with at
/// least two distinct well-known mail headers, one of them a header plain
/// notes do not have (`From`, `Received`, `Message-ID`, `MIME-Version`, ...).
pub(super) fn looks_like_email(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SNIFF_LIMIT)];
    let mut known: Vec<&str> = Vec::new();
    let mut in_header = false;
    for line in head.split_inclusive(|&b| b == b'\n') {
        let Some(line) = line.strip_suffix(b"\n") else {
            return false; // no blank line (within the limit)
        };
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            return known.len() >= 2 && known.iter().any(|name| STRONG_HEADERS.contains(name));
        }
        if matches!(line[0], b' ' | b'\t') {
            if !in_header {
                return false;
            }
            continue;
        }
        let Some(name) = field_name(line) else {
            return false;
        };
        in_header = true;
        if let Some(known_name) = KNOWN_HEADERS
            .iter()
            .find(|known_name| name.eq_ignore_ascii_case(known_name.as_bytes()))
            && !known.contains(known_name)
        {
            known.push(known_name);
        }
    }
    false
}

/// The name of a `Name: value` header line. RFC 5322 field names are
/// printable ASCII except ':' (no spaces).
fn field_name(line: &[u8]) -> Option<&[u8]> {
    let colon = line.iter().position(|&b| b == b':')?;
    let name = &line[..colon];
    (!name.is_empty() && name.iter().all(|b| (33..=126).contains(b))).then_some(name)
}

/// Markdown for an email: the subject as a heading, then From, To, Cc and
/// Date, then the text body (the text/plain parts, or the HTML body
/// stripped to text if there is none), then the attachment names. The
/// content of attachments is not extracted.
pub(super) fn to_markdown(bytes: &[u8]) -> Result<String, ExtractError> {
    let first_line = bytes.split(|&b| b == b'\n').next().unwrap_or_default();
    if field_name(first_line).is_none() {
        return Err(ExtractError::Failed(
            "not an email: no header fields".into(),
        ));
    }
    let message = MessageParser::default()
        .parse(bytes)
        .ok_or_else(|| ExtractError::Failed("cannot parse the email".into()))?;
    let mut markdown = format!("# {}\n\n", message.subject().unwrap_or("(no subject)"));
    for (label, address) in [
        ("From", message.from()),
        ("To", message.to()),
        ("Cc", message.cc()),
    ] {
        if let Some(address) = address {
            markdown.push_str(&format!("- {label}: {}\n", addresses(address)));
        }
    }
    if let Some(date) = message.date() {
        markdown.push_str(&format!("- Date: {}\n", date.to_rfc822()));
    }
    for i in 0..message.text_body_count() {
        if let Some(text) = message.body_text(i) {
            markdown.push('\n');
            markdown.push_str(text.replace("\r\n", "\n").trim_end());
            markdown.push('\n');
        }
    }
    let attachments: Vec<String> = message
        .attachments()
        .map(|part| match part.attachment_name() {
            Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => match part.content_type() {
                Some(ct) => match ct.subtype() {
                    Some(sub) => format!("(unnamed {}/{sub})", ct.ctype()),
                    None => format!("(unnamed {})", ct.ctype()),
                },
                None => "(unnamed)".to_owned(),
            },
        })
        .collect();
    if !attachments.is_empty() {
        markdown.push_str("\n## Attachments\n\n");
        for name in attachments {
            markdown.push_str(&format!("- {name}\n"));
        }
    }
    Ok(markdown)
}

/// `Name <address>, address, ...`
fn addresses(address: &Address<'_>) -> String {
    address
        .iter()
        .map(|addr| match (addr.name(), addr.address()) {
            (Some(name), Some(email)) => format!("{name} <{email}>"),
            (Some(only), None) | (None, Some(only)) => only.to_owned(),
            (None, None) => String::new(),
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

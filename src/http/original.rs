//! Streaming a stored original back with safe headers.

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use tokio_util::io::ReaderStream;

use crate::documents::Document;
use crate::originals::OriginalsStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// Shown by the browser if it can.
    Inline,
    /// Always downloaded.
    Attachment,
}

/// The original of `document` as `content_type`, with `nosniff` and a
/// `Content-Disposition` carrying the original file name. The error is a
/// detail for the log.
pub async fn respond(
    store: &OriginalsStore,
    document: &Document,
    content_type: &str,
    disposition: Disposition,
) -> Result<Response, String> {
    let path = store.path(&document.file_ref).map_err(|e| e.to_string())?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| format!("original {}: {e}", path.display()))?;

    let mut response = Body::from_stream(ReaderStream::new(file)).into_response();
    let headers = response.headers_mut();
    let content_type = HeaderValue::from_str(content_type)
        .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CONTENT_LENGTH, document.size_bytes.into());
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(value) = HeaderValue::from_str(&content_disposition(
        disposition,
        &document.original_filename,
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

/// The header value with an ASCII fallback name and the exact UTF-8 name (RFC 6266).
fn content_disposition(disposition: Disposition, filename: &str) -> String {
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded: String = filename
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let kind = match disposition {
        Disposition::Inline => "inline",
        Disposition::Attachment => "attachment",
    };
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_escapes_names() {
        assert_eq!(
            content_disposition(Disposition::Inline, "bill.pdf"),
            "inline; filename=\"bill.pdf\"; filename*=UTF-8''bill.pdf"
        );
        assert_eq!(
            content_disposition(Disposition::Attachment, "Relevé \"mars\".pdf"),
            "attachment; filename=\"Relev_ _mars_.pdf\"; filename*=UTF-8''Relev%C3%A9%20%22mars%22.pdf"
        );
    }
}

//! Response headers and the cross-site check for the UI.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;

/// Pages load scripts, styles, images and frames from this origin only:
/// no inline script or style, no plugins, no eval (htmx runs with
/// `allowEval: false`).
const PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self'; frame-src 'self'; connect-src 'self'; form-action 'self'; \
    base-uri 'none'; frame-ancestors 'self'";

/// Originals are only served inline as PDF, PNG or JPEG (never HTML or
/// SVG), so their policy only limits who may frame them. A stricter one
/// could stop browsers' built-in PDF viewers from working.
pub const FILE_CSP: &str = "frame-ancestors 'self'";

/// Headers on every UI response; a handler may set its own CSP first.
pub async fn headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, PAGE_CSP),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // Same-origin framing is allowed for the document viewer.
        (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// CSRF guard for state-changing requests. Browsers send `Origin` (and
/// `Sec-Fetch-Site`) with a POST; a request from another site, or one whose
/// origin cannot be compared with `Host`, is refused. Requests with
/// neither header do not come from a browser page and pass.
pub fn same_origin(headers: &HeaderMap) -> Result<(), (StatusCode, String)> {
    let refused = || {
        Err((
            StatusCode::FORBIDDEN,
            "cross-site upload refused (the request did not come from this site)".to_owned(),
        ))
    };
    let header = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    if header("sec-fetch-site").is_some_and(|site| site == "cross-site" || site == "same-site") {
        return refused();
    }
    let Some(origin) = header("origin") else {
        return Ok(());
    };
    let authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    match (authority, header("host")) {
        (Some(authority), Some(host)) if authority.eq_ignore_ascii_case(host) => Ok(()),
        _ => refused(),
    }
}

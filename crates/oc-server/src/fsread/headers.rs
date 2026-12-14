//! Response header helpers: content disposition and type, ETag, Last-Modified and conditional-request checks.

use axum::http::{HeaderMap, HeaderValue, header};
use regex::Regex;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `ContentHeaders.CONTENT_SECURITY_POLICY`: media elements still load the bytes; a browser that opens the response
/// as a page gets a sandboxed, inert document.
pub const CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; img-src 'self'; media-src 'self'; sandbox";

/// `ContentHeaders.disposition`: RFC 6266, an ASCII filename for older clients plus the exact UTF-8 name in
/// `filename*`; `attachment` alone for an empty name.
pub fn disposition(name: &str) -> String {
    if name.is_empty() {
        return "attachment".into();
    }
    // `[^\x20-\x7e]|["\\%]` matches UTF-16 code units: a character outside the BMP becomes two `_`.
    let mut fallback = String::new();
    for c in name.chars() {
        match c {
            '"' | '\\' | '%' => fallback.push('_'),
            ' '..='~' => fallback.push(c),
            _ => {
                for _ in 0..c.len_utf16() {
                    fallback.push('_');
                }
            }
        }
    }
    // `encodeURIComponent`, then `'()*` escaped too.
    let mut encoded = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~".contains(&b) {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

/// `ContentHeaders.download`'s type: documents, scripts and XML (including SVG) go out as plain text, since clients
/// read them as bytes and pick their own type from the path.
pub fn download_type(mime: &str) -> &str {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^(text/html|text/javascript|application/(x-)?javascript)(?-u:\b)|[/+]xml(?-u:\b)",
        )
        .expect("regex")
    });
    if RE.is_match(mime) {
        "text/plain; charset=utf-8"
    } else {
        mime
    }
}

/// `path.basename` of a requested path (Node's, for this platform).
pub(super) fn basename(path: &str) -> &str {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let trimmed = path.trim_end_matches(separators);
    trimmed.rsplit(separators).next().unwrap_or("")
}

/// `ContentHeaders.download({path, mime})`: raw file bytes are always a download, never rendered as a page on the
/// server's origin.
pub(super) fn download(h: &mut HeaderMap, path: &str, mime: &str) {
    if let Ok(v) = HeaderValue::from_str(download_type(mime)) {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&disposition(basename(path))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

/// Weak ETag `W/"<size hex>-<mtime ms hex | 0>"`.
pub fn etag(size: u64, mtime_ms: Option<i64>) -> String {
    let m = match mtime_ms {
        Some(ms) => format!("{ms:x}"),
        None => "0".into(),
    };
    format!("W/\"{size:x}-{m}\"")
}

/// `Date.toUTCString()` of an epoch-ms timestamp.
pub fn http_date(ms: i64) -> String {
    let t = if ms >= 0 {
        UNIX_EPOCH + Duration::from_millis(ms as u64)
    } else {
        UNIX_EPOCH
    };
    httpdate::fmt_http_date(t)
}

fn parse_date(s: &str) -> Option<SystemTime> {
    httpdate::parse_http_date(s.trim()).ok()
}

pub(super) fn strip_weak(tag: &str) -> &str {
    let t = tag.trim();
    if t.len() >= 2 && t[..2].eq_ignore_ascii_case("w/") {
        &t[2..]
    } else {
        t
    }
}

pub(super) fn header_str<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

pub(crate) fn is_not_modified(
    headers: &HeaderMap,
    etag: &str,
    last_modified: Option<&str>,
) -> bool {
    if let Some(inm) = header_str(headers, "if-none-match") {
        return inm
            .split(',')
            .any(|t| t.trim() == "*" || strip_weak(t) == strip_weak(etag));
    }
    match (header_str(headers, "if-modified-since"), last_modified) {
        (Some(ims), Some(lm)) => match (parse_date(lm), parse_date(ims)) {
            (Some(a), Some(b)) => a <= b,
            _ => false,
        },
        _ => false,
    }
}

pub(super) fn matches_if_range(
    if_range: Option<&str>,
    etag: &str,
    last_modified: Option<&str>,
) -> bool {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)^\s*(w/)?""#).expect("regex"));
    let Some(ir) = if_range else { return true };
    if QUOTED.is_match(ir) {
        return strip_weak(ir) == strip_weak(etag);
    }
    match (last_modified.and_then(parse_date), parse_date(ir)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

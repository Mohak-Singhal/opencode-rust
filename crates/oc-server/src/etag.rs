//! Weak `ETag` and RFC 9110 `If-None-Match` (`304`) middleware (`packages/server/src/middleware/etag.ts`, #72725).

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use sha2::{Digest, Sha256};

const MAX_ETAG_BYTES: usize = 2 * 1024 * 1024;
const VARY_HEADERS: &[&str] = &["Accept-Encoding", "Authorization", "X-OpenCode-Directory"];

const CACHEABLE_PATHS: &[&str] = &[
    "/api/config",
    "/api/config/shell",
    "/api/model",
    "/api/provider",
    "/api/agent",
    "/api/skill",
    "/api/project",
    "/api/location",
];

fn is_cacheable_path(path: &str) -> bool {
    CACHEABLE_PATHS.contains(&path)
}

fn is_json_content_type(content_type: Option<&str>) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let media = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

fn has_no_store(cache_control: Option<&str>) -> bool {
    cache_control.is_some_and(|cc| {
        cc.to_ascii_lowercase()
            .split([',', ' ', ';', '='])
            .any(|part| part == "no-store")
    })
}

fn strip_weak(tag: &str) -> &str {
    let trimmed = tag.trim();
    trimmed
        .strip_prefix("W/")
        .or_else(|| trimmed.strip_prefix("w/"))
        .unwrap_or(trimmed)
}

pub(crate) fn matches_if_none_match(header: Option<&str>, etag: &str) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed == "*" {
        return true;
    }
    let target = strip_weak(etag);
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut matched = false;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if i + 1 < bytes.len() && (bytes[i] == b'W' || bytes[i] == b'w') && bytes[i + 1] == b'/' {
            i += 2;
        }
        if bytes.get(i) != Some(&b'"') {
            return false;
        }
        let Some(rel_close) = bytes[i + 1..].iter().position(|&b| b == b'"') else {
            return false;
        };
        let close = i + 1 + rel_close;
        if &trimmed[i..=close] == target {
            matched = true;
        }
        i = close + 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i < bytes.len() {
            if bytes[i] != b',' {
                return false;
            }
            i += 1;
        }
    }
    matched
}

fn merge_vary(existing: Option<&str>) -> String {
    let Some(existing) = existing.filter(|s| !s.trim().is_empty()) else {
        return VARY_HEADERS.join(", ");
    };
    let mut tokens: Vec<String> = existing
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.iter().any(|t| t == "*") {
        return "*".into();
    }
    for &h in VARY_HEADERS {
        if !tokens.iter().any(|t| t.eq_ignore_ascii_case(h)) {
            tokens.push(h.to_string());
        }
    }
    tokens.join(", ")
}

fn compute_etag(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    format!("W/\"{encoded}\"")
}

/// Place before `CompressionLayer` so validators hash uncompressed bytes and `304` skips compression.
pub(crate) async fn middleware(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let cacheable =
        (method == Method::GET || method == Method::HEAD) && is_cacheable_path(req.uri().path());
    if !cacheable {
        return next.run(req).await;
    }
    let if_none_match = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let res = next.run(req).await;
    if res.status() != StatusCode::OK {
        return res;
    }
    if res.headers().contains_key(header::ETAG)
        || res.headers().contains_key(header::CONTENT_ENCODING)
    {
        return res;
    }
    let cache_control = res
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if has_no_store(cache_control.as_deref()) {
        return res;
    }
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    if !is_json_content_type(ct) {
        return res;
    }
    if let Some(len) = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        && len > MAX_ETAG_BYTES
    {
        return res;
    }
    let (parts, body) = res.into_parts();
    use futures::StreamExt as _;
    let mut stream = body.into_data_stream();
    let mut buf = Vec::new();
    let mut overflow = false;
    while let Some(item) = stream.next().await {
        let Ok(chunk) = item else {
            return Response::from_parts(parts, Body::empty());
        };
        if buf.len().saturating_add(chunk.len()) > MAX_ETAG_BYTES {
            buf.extend_from_slice(&chunk);
            overflow = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    if overflow {
        let prefix = futures::stream::once(async move {
            Ok::<_, axum::Error>(bytes::Bytes::from(buf))
        });
        let rest = stream;
        return Response::from_parts(parts, Body::from_stream(prefix.chain(rest)));
    }
    let bytes = bytes::Bytes::from(buf);
    let etag = compute_etag(&bytes);
    let existing_vary = parts
        .headers
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let vary = merge_vary(existing_vary.as_deref());
    let cc = cache_control.unwrap_or_else(|| "no-cache".into());

    if matches_if_none_match(if_none_match.as_deref(), &etag) {
        let mut out = StatusCode::NOT_MODIFIED.into_response();
        let h = out.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&etag) {
            h.insert(header::ETAG, v);
        }
        if let Ok(v) = HeaderValue::from_str(&cc) {
            h.insert(header::CACHE_CONTROL, v);
        }
        if let Ok(v) = HeaderValue::from_str(&vary) {
            h.insert(header::VARY, v);
        }
        return out;
    }

    let mut out = Response::from_parts(parts, Body::from(bytes));
    let h = out.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    if let Ok(v) = HeaderValue::from_str(&cc) {
        h.insert(header::CACHE_CONTROL, v);
    }
    if let Ok(v) = HeaderValue::from_str(&vary) {
        h.insert(header::VARY, v);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_etag_matches_if_none_match() {
        let tag = compute_etag(br#"{"ok":true}"#);
        assert!(tag.starts_with("W/\""));
        assert!(matches_if_none_match(Some(&tag), &tag));
        let strong = strip_weak(&tag);
        assert!(matches_if_none_match(Some(strong), &tag));
        assert!(matches_if_none_match(Some("*"), &tag));
        assert!(matches_if_none_match(
            Some(&format!("\"other\", {tag}")),
            &tag
        ));
        assert!(!matches_if_none_match(Some("\"other\""), &tag));
        assert!(!matches_if_none_match(None, &tag));
    }

    #[test]
    fn merge_vary_preserves_existing_and_adds_defaults() {
        assert_eq!(
            merge_vary(None),
            "Accept-Encoding, Authorization, X-OpenCode-Directory"
        );
        assert_eq!(
            merge_vary(Some("Origin, accept-encoding")),
            "Origin, accept-encoding, Authorization, X-OpenCode-Directory"
        );
        assert_eq!(merge_vary(Some("*")), "*");
    }
}

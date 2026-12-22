//! Per-frame flushed gzip compression for `GET /api/event` (`packages/server/src/process.ts`, #72717).
//!
//! `/api/event` sets `Cache-Control: no-cache, no-transform` so proxies do not buffer it, which
//! also causes `CompressionLayer` to skip it. This middleware compresses explicitly with gzip
//! level 6 + `Z_SYNC_FLUSH` after every frame (only when the client explicitly accepts `gzip`,
//! never `*` or `br` alone) while preserving `no-transform`.

use std::io::Write as _;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::StreamExt as _;

fn is_valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                        | b'-'
                )
        })
}

fn parse_qvalue(s: &str) -> Option<f64> {
    let q = s.strip_prefix("q=")?;
    match q {
        "0" | "0." => Some(0.0),
        "1" | "1." => Some(1.0),
        _ if q.starts_with("0.") && q.len() <= 5 && q[2..].bytes().all(|b| b.is_ascii_digit()) => {
            q.parse().ok()
        }
        _ if q.starts_with("1.") && q.len() <= 5 && q[2..].bytes().all(|b| b == b'0') => Some(1.0),
        _ => None,
    }
}

/// Mirrors upstream `acceptsExplicitGzip`: only returns `true` when `gzip` is explicitly listed
/// with quality `> 0`. Wildcard `*` and malformed headers return `false`.
pub(crate) fn accepts_explicit_gzip(header: Option<&str>) -> bool {
    let Some(raw) = header else {
        return false;
    };
    let mut quality: Option<f64> = None;
    for part in raw.split(',') {
        let trimmed = part.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            continue;
        }
        let mut iter = trimmed.split(';').map(str::trim);
        let Some(token) = iter.next() else {
            return false;
        };
        if !is_valid_token(token) {
            return false;
        }
        let q = match (iter.next(), iter.next()) {
            (None, None) => 1.0,
            (Some(param), None) => match parse_qvalue(param) {
                Some(q) => q,
                None => return false,
            },
            _ => return false,
        };
        if token == "gzip" {
            quality = Some(q);
        }
    }
    quality.is_some_and(|q| q > 0.0)
}

fn vary_with_accept_encoding(existing: Option<&str>) -> String {
    let Some(raw) = existing.filter(|s| !s.trim().is_empty()) else {
        return "Accept-Encoding".into();
    };
    let has_ae = raw.split(',').any(|m| {
        let t = m.trim();
        t == "*" || t.eq_ignore_ascii_case("accept-encoding")
    });
    if has_ae {
        raw.to_string()
    } else {
        format!("{raw}, Accept-Encoding")
    }
}

fn is_event_stream(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|ct| ct.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// Place inside `CompressionLayer` (which already skips `text/event-stream` and `no-transform`).
pub(crate) async fn middleware(req: Request, next: Next) -> Response {
    if req.method() != Method::GET || req.uri().path() != "/api/event" {
        return next.run(req).await;
    }
    let accept_encoding = req
        .headers()
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut res = next.run(req).await;
    if res.status() != StatusCode::OK || res.headers().contains_key(header::CONTENT_ENCODING) {
        return res;
    }
    let ct = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    if !is_event_stream(ct) {
        return res;
    }
    let existing_vary = res
        .headers()
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let vary = vary_with_accept_encoding(existing_vary.as_deref());
    if !accepts_explicit_gzip(accept_encoding.as_deref()) {
        if let Ok(v) = HeaderValue::from_str(&vary) {
            res.headers_mut().insert(header::VARY, v);
        }
        return res;
    }

    let (mut parts, body) = res.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    if let Ok(v) = HeaderValue::from_str(&vary) {
        parts.headers.insert(header::VARY, v);
    }

    let input = body.into_data_stream();
    let encoder = Some(GzEncoder::new(Vec::new(), Compression::new(6)));
    let stream = futures::stream::unfold((input, encoder), |(mut input, mut encoder)| async move {
        let enc = encoder.as_mut()?;
        match input.next().await {
            Some(Ok(chunk)) => {
                if let Err(err) = enc.write_all(&chunk).and_then(|()| enc.flush()) {
                    return Some((Err(axum::Error::new(err)), (input, None)));
                }
                let out = std::mem::take(enc.get_mut());
                Some((Ok::<Bytes, axum::Error>(Bytes::from(out)), (input, encoder)))
            }
            Some(Err(err)) => Some((Err(err), (input, None))),
            None => {
                let enc = encoder.take()?;
                match enc.finish() {
                    Ok(tail) if !tail.is_empty() => {
                        Some((Ok(Bytes::from(tail)), (input, None)))
                    }
                    Ok(_) => None,
                    Err(err) => Some((Err(axum::Error::new(err)), (input, None))),
                }
            }
        }
    });

    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    #[test]
    fn explicit_gzip_parsing() {
        assert!(accepts_explicit_gzip(Some("gzip")));
        assert!(accepts_explicit_gzip(Some("br, gzip")));
        assert!(accepts_explicit_gzip(Some("gzip;q=0.5")));
        assert!(accepts_explicit_gzip(Some("gzip; q=1.0")));
        assert!(accepts_explicit_gzip(Some("gzip;q=0, gzip;q=1")));
        assert!(!accepts_explicit_gzip(Some("gzip;q=0")));
        assert!(!accepts_explicit_gzip(Some("gzip;q=1, gzip;q=0")));
        assert!(!accepts_explicit_gzip(Some("*")));
        assert!(!accepts_explicit_gzip(Some("br")));
        assert!(!accepts_explicit_gzip(Some("deflate, br")));
        assert!(!accepts_explicit_gzip(Some("gzip;bad")));
        assert!(!accepts_explicit_gzip(None));
    }

    #[test]
    fn vary_and_content_type_helpers() {
        assert_eq!(vary_with_accept_encoding(None), "Accept-Encoding");
        assert_eq!(
            vary_with_accept_encoding(Some("Origin")),
            "Origin, Accept-Encoding"
        );
        assert_eq!(
            vary_with_accept_encoding(Some("Origin, accept-encoding")),
            "Origin, accept-encoding"
        );
        assert_eq!(vary_with_accept_encoding(Some("*")), "*");
        assert!(is_event_stream(Some("text/event-stream")));
        assert!(is_event_stream(Some("text/event-stream; charset=utf-8")));
        assert!(!is_event_stream(Some("application/json")));
    }

    #[test]
    fn sync_flush_emits_decodable_frame_before_finish() {
        let frame = b"data: {\"type\":\"server.connected\"}\n\n";
        let mut enc = GzEncoder::new(Vec::new(), Compression::new(6));
        enc.write_all(frame).unwrap();
        enc.flush().unwrap();
        let flushed = std::mem::take(enc.get_mut());
        assert!(!flushed.is_empty());

        let mut dec = flate2::read::GzDecoder::new(&flushed[..]);
        let mut out = vec![0u8; frame.len()];
        dec.read_exact(&mut out).unwrap();
        assert_eq!(&out[..], frame);
    }
}

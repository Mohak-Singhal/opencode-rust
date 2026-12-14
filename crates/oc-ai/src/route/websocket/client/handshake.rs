//! Handshake text: the accept key, `Host` and caller headers, the upgrade and `CONNECT` requests, and response-head parsing.

use super::{BoxIo, EXTENSIONS_OFFER, GUID, MAX_HEAD};
use crate::route::Headers;
use base64::Engine;
use sha1::Digest;
use tokio::io::AsyncReadExt;

/// `Sec-WebSocket-Accept` for a key.
pub fn accept_key(key: &str) -> String {
    let mut sha = sha1::Sha1::new();
    sha.update(key.as_bytes());
    sha.update(GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(sha.finalize())
}

/// `HostFormatter`: the host with `:port` unless it is the scheme's default.
fn host_header(host: &str, port: u16, secure: bool) -> String {
    if (secure && port == 443) || (!secure && port == 80) {
        host.to_string()
    } else {
        format!("{host}:{port}")
    }
}

/// WebKit's `HTTPHeaderNames.in` (Bun 1.4.4): names `Headers` stores as known headers, in their default case.
const KNOWN_HEADERS: &[&str] = &[
    "Accept",
    "Accept-Charset",
    "Accept-Language",
    "Accept-Encoding",
    "Accept-Ranges",
    "Access-Control-Allow-Credentials",
    "Access-Control-Allow-Headers",
    "Access-Control-Allow-Methods",
    "Access-Control-Allow-Origin",
    "Access-Control-Expose-Headers",
    "Access-Control-Max-Age",
    "Access-Control-Request-Headers",
    "Access-Control-Request-Method",
    "Age",
    "Authorization",
    "Cache-Control",
    "Connection",
    "Content-Disposition",
    "Content-Encoding",
    "Content-Language",
    "Content-Length",
    "Content-Location",
    "Content-Security-Policy",
    "Content-Security-Policy-Report-Only",
    "Content-Type",
    "Content-Range",
    "Cookie",
    "Cookie2",
    "Cross-Origin-Embedder-Policy",
    "Cross-Origin-Embedder-Policy-Report-Only",
    "Cross-Origin-Opener-Policy",
    "Cross-Origin-Opener-Policy-Report-Only",
    "Cross-Origin-Resource-Policy",
    "Date",
    "DNT",
    "Default-Style",
    "ETag",
    "Expect",
    "Expires",
    "Host",
    "If-Match",
    "If-Modified-Since",
    "If-None-Match",
    "If-Range",
    "If-Unmodified-Since",
    "Keep-Alive",
    "Last-Event-ID",
    "Last-Modified",
    "Link",
    "Location",
    "Origin",
    "Ping-From",
    "Ping-To",
    "Purpose",
    "Pragma",
    "Proxy-Authorization",
    "Proxy-Connection",
    "Range",
    "Referer",
    "Referrer-Policy",
    "Refresh",
    "Report-To",
    "Sec-Fetch-Dest",
    "Sec-Fetch-Mode",
    "Sec-WebSocket-Accept",
    "Sec-WebSocket-Extensions",
    "Sec-WebSocket-Key",
    "Sec-WebSocket-Protocol",
    "Sec-WebSocket-Version",
    "Server-Timing",
    "Service-Worker",
    "Service-Worker-Allowed",
    "Service-Worker-Navigation-Preload",
    "Set-Cookie",
    "Set-Cookie2",
    "SourceMap",
    "TE",
    "Timing-Allow-Origin",
    "Trailer",
    "Transfer-Encoding",
    "Upgrade",
    "Upgrade-Insecure-Requests",
    "User-Agent",
    "Vary",
    "Via",
    "X-Content-Type-Options",
    "X-DNS-Prefetch-Control",
    "X-Frame-Options",
    "X-SourceMap",
    "X-XSS-Protection",
    "X-Temp-Tablet",
    "Icy-MetaInt",
    "Icy-Metadata",
];

/// The handshake headers as Bun iterates a `Headers` built from them (`FetchHeaders::Iterator` with
/// `lowerCaseKeys = false`): known names in their default case, others as given; values without surrounding
/// whitespace; sorted by name (code point order, so the capitalised known names come first).
pub fn fetch_headers(headers: &Headers) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| {
            let name = KNOWN_HEADERS
                .iter()
                .find(|k| k.eq_ignore_ascii_case(name))
                .map_or_else(|| name.clone(), |k| k.to_string());
            (
                name,
                value.trim_matches([' ', '\t', '\r', '\n']).to_string(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The upgrade request (`build_request_body`). Caller headers named like a handshake header are skipped, and a
/// caller `host` replaces the computed one.
pub fn upgrade_request(
    path: &str,
    host: &str,
    port: u16,
    secure: bool,
    key: &str,
    headers: &Headers,
    authorization: Option<&str>,
) -> Vec<u8> {
    let mut out = format!("GET {path} HTTP/1.1\r\n");
    let custom_host = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.clone());
    out.push_str(&format!(
        "Host: {}\r\n",
        custom_host.unwrap_or_else(|| host_header(host, port, secure))
    ));
    out.push_str("Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n");
    out.push_str(&format!("Sec-WebSocket-Extensions: {EXTENSIONS_OFFER}\r\n"));
    out.push_str(&format!("Sec-WebSocket-Key: {key}\r\n"));
    if let Some(auth) = authorization
        && !headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"))
    {
        out.push_str(&format!("Authorization: {auth}\r\n"));
    }
    const SKIPPED: [&str; 7] = [
        "host",
        "connection",
        "upgrade",
        "sec-websocket-version",
        "sec-websocket-extensions",
        "sec-websocket-key",
        "sec-websocket-protocol",
    ];
    let mut bytes = out.into_bytes();
    for (name, value) in fetch_headers(headers) {
        if SKIPPED.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            continue;
        }
        bytes.extend_from_slice(name.as_bytes());
        bytes.extend_from_slice(b": ");
        bytes.extend_from_slice(value.as_bytes());
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(b"\r\n");
    bytes
}

/// `write_connect_request`.
pub fn connect_request(host: &str, port: u16, authorization: Option<&str>) -> Vec<u8> {
    let mut out = format!(
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let Some(auth) = authorization {
        out.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// A parsed response head.
#[derive(Debug, Clone)]
pub(crate) struct Head {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
}

/// Parses one response head from `buf`: `Ok(Some((head, consumed)))`, `Ok(None)` when incomplete, `Err` for a
/// malformed one.
fn parse_head(buf: &[u8]) -> Result<Option<(Head, usize)>, ()> {
    let prefix = &buf[..buf.len().min(7)];
    if !b"HTTP/1.".starts_with(prefix) {
        return Err(());
    }
    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Ok(None);
    };
    let text = std::str::from_utf8(&buf[..end]).map_err(|_| ())?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or(())?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().ok_or(())?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(());
    }
    let status = parts
        .next()
        .filter(|s| s.len() == 3)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or(())?;
    let reason = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(())?;
        if name.is_empty() || name.contains([' ', '\t']) {
            return Err(());
        }
        headers.push((
            name.to_string(),
            value.trim_matches([' ', '\t']).to_string(),
        ));
    }
    Ok(Some((
        Head {
            status,
            reason,
            headers,
        },
        end + 4,
    )))
}

/// Reads a final response head (skipping 1xx interim answers except 101). Returns the head and the bytes after it.
pub(super) async fn read_head(io: &mut BoxIo, buf: &mut Vec<u8>) -> Result<Head, String> {
    let mut chunk = [0u8; 4096];
    loop {
        match parse_head(buf) {
            Err(()) => return Err("Invalid response".into()),
            Ok(Some((head, used))) => {
                buf.drain(..used);
                if head.status == 100 || (102..=199).contains(&head.status) {
                    continue;
                }
                return Ok(head);
            }
            Ok(None) if buf.len() > MAX_HEAD => return Err("Response headers too large".into()),
            Ok(None) => {}
        }
        let n = io
            .read(&mut chunk)
            .await
            .map_err(|_| "Connection ended".to_string())?;
        if n == 0 {
            return Err("Connection ended".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

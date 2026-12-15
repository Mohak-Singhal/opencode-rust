//! Transport error classification (`systemCode`/`sendError` in `route/executor.ts`;
//! extracted from `transport.rs`, re-exported at `transport::`).

use crate::error::{AIError, TransportOperation};
use indexmap::IndexMap;

/// The system error code Bun reports for a connect that failed before any exchange (`ECONNREFUSED`, `ENOTFOUND`,
/// `EAI_AGAIN`, `ENETUNREACH`, `EHOSTUNREACH`, `ENETDOWN`). reqwest and tokio fold them into their connect errors,
/// told apart by the underlying cause.
pub fn system_code(error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    let mut text = String::new();
    while let Some(s) = source {
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return Some("ECONNREFUSED"),
                std::io::ErrorKind::NetworkUnreachable => return Some("ENETUNREACH"),
                std::io::ErrorKind::HostUnreachable => return Some("EHOSTUNREACH"),
                std::io::ErrorKind::NetworkDown => return Some("ENETDOWN"),
                _ => {}
            }
        }
        text.push_str(&s.to_string().to_ascii_lowercase());
        text.push('\n');
        source = s.source();
    }
    // getaddrinfo failures (`failed to lookup address information: <gai_strerror>`), as hyper's `dns error`.
    if text.contains("temporary failure in name resolution") {
        return Some("EAI_AGAIN");
    }
    if text.contains("dns error") || text.contains("failed to lookup address") {
        return Some("ENOTFOUND");
    }
    None
}

/// The message Bun's `fetch` rejects with for a failed connect with a system code: what upstream reports.
pub fn system_message(code: &str, host: &str) -> String {
    match code {
        "ECONNREFUSED" => {
            "ECONNREFUSED: Unable to connect. Is the computer able to access the url?".into()
        }
        "ENOTFOUND" | "EAI_AGAIN" => format!("getaddrinfo {code} {host}"),
        _ => format!("{code}: Was there a typo in the url or port?"),
    }
}

/// The client that sends a request to `url`: the certified client of `tls` on an `https:` URL (upstream's
/// `withClientCertificate`), else `client`. A certificate or key that can't be used fails the request the way Bun's
/// `fetch` does (`FailedToOpenSocket`).
pub fn certified(
    client: &reqwest::Client,
    tls: Option<&crate::types::ClientTls>,
    url: &str,
) -> Result<(reqwest::Client, bool), AIError> {
    let Some(tls) = tls.filter(|_| url.starts_with("https:")) else {
        return Ok((client.clone(), false));
    };
    match oc_util::http::certified_client(tls) {
        Ok(client) => Ok((client, true)),
        Err(reason) => {
            tracing::warn!(%url, %reason, "the provider's client certificate can't be used");
            let host = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(String::from))
                .unwrap_or_default();
            Err(AIError::transport(
                TransportOperation::Request,
                system_message("FailedToOpenSocket", &host),
                Some("FailedToOpenSocket"),
                Some(url),
            ))
        }
    }
}

/// A certified request answered with a redirect: Bun's `redirect: "error"` failure.
pub fn redirect_error(url: &str) -> AIError {
    AIError::transport(
        TransportOperation::Request,
        oc_util::http::unexpected_redirect(url),
        Some("UnexpectedRedirect"),
        Some(url),
    )
}

/// Whether the TLS peer ended the handshake with an alert (a server that requires a client certificate the request
/// didn't present): Bun's `EPROTO`. With TLS 1.3 the server's alert follows the client's half of the handshake, so the
/// HTTP client usually only sees the new connection close before it could be used.
fn tls_alert(error: &(dyn std::error::Error + 'static), url: &str) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    let mut text = String::new();
    while let Some(s) = source {
        text.push_str(&s.to_string());
        text.push('\n');
        let tls = s.downcast_ref::<rustls::Error>().or_else(|| {
            s.downcast_ref::<std::io::Error>()
                .and_then(|io| io.get_ref())
                .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        });
        if matches!(tls, Some(rustls::Error::AlertReceived(_))) {
            return true;
        }
        source = s.source();
    }
    url.starts_with("https:") && text.contains("connection was not ready")
}

/// `httpError` for a request that failed to send: the code and message upstream's transport reports.
pub fn send_error(error: &reqwest::Error, url: &str) -> AIError {
    if !error.is_timeout() && tls_alert(error, url) {
        return AIError::transport(
            TransportOperation::Request,
            "EPROTO: The TLS handshake failed. Does the server speak TLS on this port?",
            Some("EPROTO"),
            Some(url),
        )
        .with_cause(error);
    }
    let system = if error.is_connect() {
        system_code(error)
    } else {
        None
    };
    let (code, message) = match system {
        _ if error.is_timeout() => ("Timeout", reqwest_message(error)),
        Some(code) => {
            let host = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(String::from))
                .unwrap_or_default();
            (code, system_message(code, &host))
        }
        None if error.is_connect() => ("ConnectionError", reqwest_message(error)),
        None => ("TransportError", reqwest_message(error)),
    };
    AIError::transport(TransportOperation::Request, message, Some(code), Some(url))
        .with_cause(error)
}

pub(super) fn reqwest_message(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(s) = source {
        let text = s.to_string();
        if !message.contains(&text) {
            message = format!("{message}: {text}");
        }
        source = s.source();
    }
    message
}

pub(super) fn header_map(headers: &reqwest::header::HeaderMap) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for (name, value) in headers {
        out.insert(
            name.as_str().to_lowercase(),
            String::from_utf8_lossy(value.as_bytes()).into_owned(),
        );
    }
    out
}

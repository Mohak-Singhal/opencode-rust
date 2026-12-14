//! Pre-connect request validation and connect-failure error mapping.

use super::client;
use super::error::{WsError, transport_error};
use crate::error::{AIError, TransportOperation};
use crate::route::Headers;

fn connect_error(url: &str, message: String) -> AIError {
    transport_error(
        message,
        TransportOperation::Request,
        WsError {
            url: Some(url),
            phase: Some("connect"),
            delivery: Some("not-sent"),
            ..Default::default()
        },
    )
}

/// RFC 7230 `token` characters (a header name `Headers` accepts).
fn header_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// The checks `new WebSocket` makes synchronously, returning the parsed URL.
pub(super) fn validate_request(url: &str, headers: &Headers) -> Result<url::Url, AIError> {
    // The constructor's synchronous checks (`new WebSocket` throws; upstream reports the exception's message).
    let parsed = url::Url::parse(url)
        .map_err(|_| connect_error(url, format!("Invalid url for WebSocket {url}")))?;
    if parsed.scheme() != "ws" && parsed.scheme() != "wss" {
        return Err(connect_error(
            url,
            format!("Wrong url scheme for WebSocket {url}"),
        ));
    }
    if parsed.fragment().is_some() {
        return Err(connect_error(
            url,
            format!("URL has fragment component {url}"),
        ));
    }
    for (name, value) in headers {
        if !header_name_ok(name) {
            return Err(connect_error(url, format!("Invalid header name: '{name}'")));
        }
        if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(connect_error(
                url,
                format!("Header '{name}' has invalid value: '{value}'"),
            ));
        }
    }
    Ok(parsed)
}

pub(super) fn connect_failure_error(
    url: &str,
    parsed: &url::Url,
    failure: client::ConnectFailure,
) -> AIError {
    match failure {
        client::ConnectFailure::Thrown(message) => connect_error(url, message),
        // Bun puts the system code (ENOTFOUND, ECONNREFUSED) on the event's error; it is lifted like HTTP failures do.
        client::ConnectFailure::Failed(failure) => transport_error(
            format!(
                "Failed to open WebSocket: WebSocket connection to '{parsed}' failed: {}",
                failure.text
            ),
            TransportOperation::Request,
            WsError {
                url: Some(url),
                code: failure.code,
                phase: Some("connect"),
                delivery: Some("not-sent"),
                ..Default::default()
            },
        ),
    }
}

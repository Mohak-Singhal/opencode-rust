//! WebSocket transport errors, their annotations, and the `ws(s)` URL mapping.

use crate::error::{AIError, ErrorKind, TransportOperation, TransportType};

/// A WebSocket transport error (`transportError` in websocket.ts / model-transport.ts).
#[derive(Debug, Clone, Default)]
pub struct WsError<'a> {
    pub url: Option<&'a str>,
    pub code: Option<&'a str>,
    pub phase: Option<&'a str>,
    pub delivery: Option<&'a str>,
    pub body: Option<String>,
}

pub fn transport_error(
    message: impl Into<String>,
    operation: TransportOperation,
    input: WsError<'_>,
) -> AIError {
    let mut error = AIError::new(
        ErrorKind::Transport {
            transport: TransportType::Websocket,
            operation,
            code: input.code.map(Into::into),
            url: input.url.map(Into::into),
            phase: input.phase.map(Into::into),
            delivery: input.delivery.map(Into::into),
            recovery: None,
            timeout: None,
        },
        message,
    );
    error.body = input.body;
    error
}

/// `annotate`: phase and delivery of a transport error (other errors unchanged).
pub fn annotate(mut error: AIError, phase: &str, delivery: &str) -> AIError {
    if let ErrorKind::Transport {
        phase: p,
        delivery: d,
        ..
    } = &mut *error.kind
    {
        *p = Some(phase.into());
        *d = Some(delivery.into());
    }
    error
}

/// `toWebSocketUrl`: `https:` → `wss:`, `http:` → `ws:`.
pub fn to_websocket_url(value: &str) -> Result<String, AIError> {
    let fail = |message: String| {
        transport_error(
            message,
            TransportOperation::Request,
            WsError {
                url: Some(value),
                code: Some("invalid-url"),
                phase: Some("prepare"),
                delivery: Some("not-sent"),
                ..Default::default()
            },
        )
    };
    let mut url = url::Url::parse(value).map_err(|_| fail("Invalid URL".into()))?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(fail(format!("Unsupported WebSocket URL protocol {other}:"))),
    };
    // `url` refuses special→special scheme changes only between special and non-special schemes.
    url.set_scheme(scheme)
        .map_err(|_| fail("Invalid URL".into()))?;
    Ok(url.to_string())
}

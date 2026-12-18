//! Connecting and the initialize handshake: retries, error mapping and session setup.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::error::McpError;
use crate::protocol::{Client, ClientConfig, ElicitationHandler};
use crate::transport::Transport;
use crate::types::ClientInfo;

use super::{ConnectError, ConnectOptions, file_url};

pub(super) fn explain(error: &McpError, last_error: &Mutex<Option<String>>) -> String {
    match (error.is_connection_closed(), last_error.lock().clone()) {
        (true, Some(last)) => format!("{}: {last}", error.describe()),
        _ => error.describe(),
    }
}

/// Retries transient failures twice (250 ms, then 1 s) while the deadline allows.
pub(super) async fn retrying<T, F, Fut>(
    server: &str,
    what: &str,
    deadline: Option<Instant>,
    mut run: F,
) -> Result<T, McpError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, McpError>>,
{
    let delays = [Duration::from_millis(250), Duration::from_millis(1000)];
    let mut attempt = 0;
    loop {
        match run().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if attempt >= delays.len() || !error.is_transient() {
                    return Err(error);
                }
                let delay = delays[attempt];
                if deadline.is_some_and(|d| Instant::now() + delay >= d) {
                    return Err(error);
                }
                tracing::warn!(server = %server, error = %error.describe(), "retrying {what}");
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        }
    }
}

pub(super) struct Opened {
    pub(super) client: Arc<Client>,
}

pub(super) async fn initialize(
    options: &ConnectOptions<'_>,
    transport: Arc<dyn Transport>,
    events: mpsc::UnboundedReceiver<crate::transport::TransportEvent>,
    last_error: Arc<Mutex<Option<String>>>,
) -> Result<Opened, McpError> {
    let config = options.config;
    handshake(
        Handshake {
            server: options.server,
            directory: options.directory,
            elicitation: options.elicitation.clone(),
            client_info: options.client_info,
            roots: options.roots,
            events: options.events,
            skills: options.skills,
            negotiation: Some(config.protocol().unwrap_or_default()),
            startup: Duration::from_millis(config.startup_timeout_ms()),
        },
        transport,
        events,
        last_error,
    )
    .await
}

pub(super) struct Handshake<'a> {
    pub(super) server: &'a str,
    pub(super) directory: &'a Path,
    pub(super) elicitation: Option<Arc<dyn ElicitationHandler>>,
    pub(super) client_info: &'a ClientInfo,
    pub(super) roots: bool,
    pub(super) events: bool,
    pub(super) skills: bool,
    pub(super) negotiation: Option<crate::config::Protocol>,
    pub(super) startup: Duration,
}

pub(super) async fn handshake(
    options: Handshake<'_>,
    transport: Arc<dyn Transport>,
    events: mpsc::UnboundedReceiver<crate::transport::TransportEvent>,
    last_error: Arc<Mutex<Option<String>>>,
) -> Result<Opened, McpError> {
    let server = options.server;
    let client = Client::new(
        transport.clone(),
        events,
        ClientConfig {
            server: server.to_string(),
            client_info: options.client_info.clone(),
            negotiation: options.negotiation,
            elicitation: options.elicitation.clone(),
            root_uri: file_url(options.directory),
            without_roots: !options.roots,
            events: options.events,
            skills: options.skills,
        },
    );
    let name = server.to_string();
    // Background work such as the standalone SSE stream reports failures only here.
    client.set_on_error(move |error| {
        if matches!(error, McpError::Aborted(_)) {
            return;
        }
        let described = error.describe();
        if described.starts_with("Received a response for an unknown message ID:") {
            tracing::debug!(server = %name, "unmatched MCP response");
            return;
        }
        *last_error.lock() = Some(described.clone());
        tracing::warn!(server = %name, error = %described, "mcp transport error");
    });
    match client.connect(options.startup).await {
        Ok(()) => Ok(Opened { client }),
        Err(error) => {
            transport.close().await;
            Err(error)
        }
    }
}

/// The execution timeout of an attached client's tool calls (`ATTACHED_EXECUTION_TIMEOUT`).
pub const ATTACHED_EXECUTION_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub(super) fn connect_error(
    server: &str,
    error: &McpError,
    last_error: &Mutex<Option<String>>,
) -> ConnectError {
    match error {
        McpError::Unauthorized(message) | McpError::InsufficientScope(message) => {
            ConnectError::NeedsAuth {
                server: server.to_string(),
                message: message.clone(),
            }
        }
        McpError::UnsupportedProtocolVersion {
            message, supported, ..
        } => ConnectError::connect(
            server,
            format!(
                "{message}; the server supports {}. Set \"protocol\" for this server to one of those or to \"legacy\".",
                supported.join(", ")
            ),
        ),
        other => ConnectError::Connect {
            server: server.to_string(),
            message: explain(other, last_error),
            answered: !other.repeats(),
        },
    }
}

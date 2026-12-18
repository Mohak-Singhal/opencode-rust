//! One MCP server connection (`packages/core/src/mcp/client.ts`): transport selection,
//! transient retries, timeouts, session-expiry detection, teardown and result mapping.

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::config::ServerConfig;
use crate::error::McpError;
use crate::oauth::ConnectAuth;
use crate::protocol::{Client, ElicitationHandler, RequestOptions};
use crate::transport::TransportKind;
use crate::types::ClientInfo;

mod calls;
mod catalog;
mod handshake;
mod open;
mod target;

pub use self::handshake::ATTACHED_EXECUTION_TIMEOUT;
use self::handshake::{Handshake, Opened, connect_error, explain, handshake, initialize, retrying};
pub use self::target::{file_url, rejects_unknown_query, resolve_cwd};

const TERMINATE_TIMEOUT: Duration = Duration::from_millis(1_000);
/// SEP-2243 HeaderMismatch; the SDK does not export the constant.
const HEADER_MISMATCH: i64 = -32020;

/// Why a connect failed (`MCP.NeedsAuthError` / `MCP.ConnectError`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error("{message}")]
    NeedsAuth { server: String, message: String },
    /// `answered`: the server was reached but refused or broke the handshake, so connecting again, or differently,
    /// would not necessarily fail the same way.
    #[error("{message}")]
    Connect {
        server: String,
        message: String,
        answered: bool,
    },
}

impl ConnectError {
    pub fn connect(server: &str, message: impl Into<String>) -> ConnectError {
        ConnectError::Connect {
            server: server.to_string(),
            message: message.into(),
            answered: false,
        }
    }
}

/// `McpClient.ConnectOptions`.
pub struct ConnectOptions<'a> {
    pub server: &'a str,
    pub config: &'a ServerConfig,
    /// Resolves a relative stdio `cwd` and is the default one, and is the root `roots/list` answers with.
    pub directory: &'a Path,
    /// Remote only.
    pub auth_provider: Option<Arc<ConnectAuth>>,
    pub elicitation: Option<Arc<dyn ElicitationHandler>>,
    pub client_info: &'a ClientInfo,
    /// False declares no roots and leaves `roots/list` unanswered, for a connection no one directory owns.
    pub roots: bool,
    /// Experimental: declares MCP Events, a draft extension, and exposes [`Connection::events`] for a server that
    /// offers them.
    pub events: bool,
    /// Experimental: declares MCP Skills (SEP-2640) for servers that publish skills through resources.
    pub skills: bool,
}

type Callback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct SessionState {
    expired: Option<Callback>,
    reported: bool,
}

/// A connected MCP server. Dropping it does not close it; call [`Connection::close`].
pub struct Connection {
    server: String,
    client: Arc<Client>,
    last_error: Arc<Mutex<Option<String>>>,
    session: Arc<Mutex<SessionState>>,
    catalog: Duration,
    execution: Duration,
    closed: Mutex<bool>,
    event_types: tokio::sync::Mutex<Option<(u64, Vec<Value>)>>,
}

impl Connection {
    pub(crate) async fn list_event_types<F, Fut>(&self, load: F) -> Result<Vec<Value>, McpError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<Value>, McpError>>,
    {
        let mut cached = self.event_types.lock().await;
        let generation = self.client.event_list_generation();
        if let Some((cached_generation, events)) = cached.as_ref()
            && *cached_generation == generation
        {
            return Ok(events.clone());
        }
        let events = load().await?;
        *cached = Some((self.client.event_list_generation(), events.clone()));
        Ok(events)
    }

    pub fn client(&self) -> &Arc<Client> {
        &self.client
    }

    /// True when the connection negotiated revision 2026-07-28 or later.
    pub fn modern(&self) -> bool {
        self.client.is_modern()
    }

    /// The protocol revision the connection negotiated, such as "2025-11-25".
    pub fn protocol_version(&self) -> Option<String> {
        self.client.negotiated_protocol_version()
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// `client.getInstructions()?.trim() || undefined`.
    pub fn instructions(&self) -> Option<String> {
        self.client
            .instructions()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn session_id(&self) -> Option<String> {
        self.client.transport().session_id()
    }

    /// Maps a request failure, detecting legacy session expiry.
    fn failure(&self, error: McpError) -> McpError {
        // A tool call that relists first can fail with the list's already mapped expiry.
        if matches!(error, McpError::SessionExpired { .. }) {
            return error;
        }
        let status = error.http_status();
        let Some(status) = status else {
            return McpError::other(explain(&error, &self.last_error));
        };
        if self.client.transport().session_id().is_none()
            || self.client.transport().kind() != TransportKind::Http
        {
            return McpError::other(explain(&error, &self.last_error));
        }
        let text = match &error {
            McpError::Http { text, .. } => text.clone().unwrap_or_default(),
            _ => String::new(),
        };
        let expired = status == 404
            || (status == 400 && text.contains("Bad Request: Server not initialized"));
        if !expired {
            return McpError::other(explain(&error, &self.last_error));
        }
        let callback = {
            let mut session = self.session.lock();
            if session.reported {
                None
            } else {
                session.reported = true;
                session.expired.clone()
            }
        };
        if let Some(callback) = callback {
            callback();
        }
        McpError::SessionExpired {
            server: self.server.clone(),
        }
    }

    async fn list<F, Fut>(&self, what: &str, run: F) -> Result<Vec<Value>, McpError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<Vec<Value>, McpError>>,
    {
        self.list_value(what, run).await
    }

    /// Listing is read-only, so a transient failure is safe to retry.
    pub(crate) async fn list_value<T, F, Fut>(&self, what: &str, run: F) -> Result<T, McpError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<T, McpError>>,
    {
        let result = retrying(&self.server, what, None, run)
            .await
            .map_err(|e| self.failure(e));
        if let Err(error) = &result {
            tracing::warn!(server = %self.server, error = %error, "failed to {what}");
        }
        result
    }

    /// `failure(error).message`.
    pub(crate) fn failure_message(&self, error: McpError) -> String {
        self.failure(error).to_string()
    }

    pub(crate) fn catalog_options(&self) -> RequestOptions {
        RequestOptions {
            timeout: Some(self.catalog),
            ..Default::default()
        }
    }

    pub fn on_close(&self, callback: impl Fn(String) + Send + Sync + 'static) {
        let last_error = self.last_error.clone();
        self.client.set_on_close(move || {
            let reason = match last_error.lock().clone() {
                Some(last) => format!("Connection closed: {last}"),
                None => "Connection closed".to_string(),
            };
            callback(reason);
        });
    }

    pub fn on_session_expired(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.session.lock().expired = Some(Arc::new(callback));
    }

    pub fn on_tools_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.client.set_on_tools_changed(callback);
    }

    pub fn on_prompts_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.client.set_on_prompts_changed(callback);
    }

    pub fn on_resources_changed(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.client.set_on_resources_changed(callback);
    }

    /// Teardown: terminate the legacy HTTP session (1 s timeout) unless expiry was reported, then
    /// close the transport (killing a stdio process).
    pub async fn close(&self) {
        {
            let mut closed = self.closed.lock();
            if *closed {
                return;
            }
            *closed = true;
        }
        self.client.clear_on_error();
        // On disconnect the transport clears before rejecting pending requests, which still need the cause.
        // We initiate shutdown here, so clear any stale transport error before terminating.
        *self.last_error.lock() = None;
        let transport = self.client.transport().clone();
        let reported = self.session.lock().reported;
        if transport.session_id().is_some() && !reported {
            let result = match tokio::time::timeout(
                TERMINATE_TIMEOUT,
                transport.terminate_session(),
            )
            .await
            {
                Ok(result) => result,
                Err(_) => Err(McpError::other(format!(
                    "Timed out after {}ms",
                    TERMINATE_TIMEOUT.as_millis()
                ))),
            };
            if let Err(error) = result {
                tracing::warn!(server = %self.server, error = %error, "failed to terminate MCP session");
            }
        }
        self.client.close().await;
    }
}

#[cfg(test)]
mod query_tests;

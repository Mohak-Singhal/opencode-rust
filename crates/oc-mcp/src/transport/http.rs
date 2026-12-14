//! Streamable HTTP client transport (SDK `StreamableHTTPClientTransport`): JSON-RPC over POST
//! with JSON or SSE responses, `Mcp-Session-Id` / `Mcp-Protocol-Version` headers, the
//! standalone GET SSE stream for server notifications, SSE resumption/reconnection, the auth
//! provider's `onUnauthorized` on 401 (a 403 `insufficient_scope` needs a new login, since a
//! connection's provider cannot step up) and session termination via DELETE.
//! There is no legacy HTTP+SSE fallback (v2 removed it).

use std::sync::{Arc, Weak};

use async_trait::async_trait;
use indexmap::IndexMap;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{EventSink, SendOptions, Transport, TransportEvent, TransportKind};
use crate::error::{McpError, SdkErrorCode};
use crate::jsonrpc;
use crate::oauth::ConnectAuth;
use crate::oauth::fetch::{Fetcher, HttpRequest};

mod headers;
mod post;
mod sse;
mod stream;

use self::headers::{
    Headers, encode_param_value, header_delete, header_get, header_set, insufficient_scope,
    media_type, merge_accept,
};
pub use self::sse::{SseEvent, SseParser};
use self::stream::SseOptions;

const PROTOCOL_VERSION_META_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const RESERVED_HEADERS: [&str; 6] = [
    "authorization",
    "content-type",
    "mcp-protocol-version",
    "mcp-method",
    "mcp-name",
    "mcp-session-id",
];
const INITIAL_RECONNECTION_DELAY_MS: f64 = 1000.0;
const MAX_RECONNECTION_DELAY_MS: f64 = 30000.0;
const RECONNECTION_GROW_FACTOR: f64 = 1.5;
const MAX_RECONNECTION_RETRIES: u32 = 2;

pub struct HttpOptions {
    pub url: Url,
    /// Configured request headers (`requestInit.headers`).
    pub headers: Option<IndexMap<String, String>>,
    pub auth_provider: Option<Arc<ConnectAuth>>,
    pub fetch: Fetcher,
}

pub struct HttpTransport {
    url: Url,
    headers: Option<IndexMap<String, String>>,
    provider: Option<Arc<ConnectAuth>>,
    fetch: Fetcher,
    events: EventSink,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    abort: Mutex<Option<CancellationToken>>,
    server_retry_ms: Mutex<Option<u64>>,
    this: Weak<HttpTransport>,
}

impl HttpTransport {
    pub fn new(options: HttpOptions, events: EventSink) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            url: options.url,
            headers: options.headers,
            provider: options.auth_provider,
            fetch: options.fetch,
            events,
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            abort: Mutex::new(None),
            server_retry_ms: Mutex::new(None),
            this: this.clone(),
        })
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    fn emit(&self, event: TransportEvent) {
        let _ = self.events.send(event);
    }

    fn abort_token(&self) -> CancellationToken {
        self.abort.lock().clone().unwrap_or_default()
    }

    fn intentional_abort(&self, request: Option<&CancellationToken>) -> bool {
        self.abort.lock().as_ref().is_some_and(|t| t.is_cancelled())
            || request.is_some_and(|t| t.is_cancelled())
    }

    /// A token cancelled when either the transport or the request is aborted.
    fn signal(&self, request: Option<&CancellationToken>) -> CancellationToken {
        let token = self.abort_token().child_token();
        if let Some(request) = request {
            let request = request.clone();
            let token2 = token.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = request.cancelled() => token2.cancel(),
                    _ = token2.cancelled() => {}
                }
            });
        }
        token
    }

    async fn common_headers(&self) -> Result<Headers, McpError> {
        let mut headers: Headers = Vec::new();
        if let Some(provider) = &self.provider
            && let Some(token) = provider.token().await?
        {
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        }
        if let Some(session) = self.session_id.lock().clone() {
            headers.push(("mcp-session-id".into(), session));
        }
        if let Some(version) = self.protocol_version.lock().clone() {
            headers.push(("mcp-protocol-version".into(), version));
        }
        for (k, v) in self.headers.iter().flatten() {
            header_set(&mut headers, k, v);
        }
        Ok(headers)
    }

    /// The 401 path: `onUnauthorized` and one retry when the provider has it, else `UnauthorizedError`; a 401 on the
    /// retry is final.
    async fn unauthorized(
        &self,
        headers: &reqwest::header::HeaderMap,
        is_auth_retry: bool,
        status_text: String,
    ) -> Result<(), McpError> {
        let Some(provider) = &self.provider else {
            return Err(McpError::Unauthorized("Unauthorized".into()));
        };
        if provider.handles_unauthorized() && !is_auth_retry {
            return provider.on_unauthorized(headers).await;
        }
        if is_auth_retry {
            return Err(McpError::Http {
                code: SdkErrorCode::ClientHttpAuthentication,
                message: "Server returned 401 after re-authentication".into(),
                status: 401,
                status_text,
                text: None,
            });
        }
        Err(McpError::Unauthorized("Unauthorized".into()))
    }
}

fn is_modern_enveloped(message: &Value) -> bool {
    jsonrpc::is_request(message)
        && message
            .get("params")
            .and_then(|p| p.get("_meta"))
            .and_then(|m| m.get(PROTOCOL_VERSION_META_KEY))
            .and_then(Value::as_str)
            .is_some_and(|v| v >= "2026-07-28")
}

#[async_trait]
impl Transport for HttpTransport {
    async fn start(&self) -> Result<(), McpError> {
        let mut abort = self.abort.lock();
        if abort.is_some() {
            return Err(McpError::other(
                "StreamableHTTPClientTransport already started! If using Client class, note that connect() calls start() automatically.",
            ));
        }
        *abort = Some(CancellationToken::new());
        Ok(())
    }

    async fn send(&self, message: Value, options: SendOptions) -> Result<(), McpError> {
        let this = self
            .this
            .upgrade()
            .ok_or_else(|| McpError::other("Not connected"))?;
        this.send_inner(message, options, false).await
    }

    async fn close(&self) {
        if let Some(abort) = self.abort.lock().as_ref() {
            abort.cancel();
        }
        self.emit(TransportEvent::Closed);
    }

    fn session_id(&self) -> Option<String> {
        self.session_id.lock().clone()
    }

    fn set_protocol_version(&self, version: &str) {
        *self.protocol_version.lock() = Some(version.to_string());
    }

    async fn terminate_session(&self) -> Result<(), McpError> {
        if self.session_id.lock().is_none() {
            return Ok(());
        }
        let result = async {
            let headers = self.common_headers().await?;
            let request = HttpRequest {
                method: Method::DELETE,
                url: self.url.clone(),
                headers,
                body: None,
            };
            let abort = self.abort_token();
            let response = self.fetch.fetch_stream(request, &abort).await?;
            let status = response.status();
            let _ = response.bytes().await;
            if !status.is_success() && status.as_u16() != 405 {
                return Err(McpError::Http {
                    code: SdkErrorCode::ClientHttpFailedToTerminateSession,
                    message: format!(
                        "Failed to terminate session: {}",
                        status.canonical_reason().unwrap_or("")
                    ),
                    status: status.as_u16(),
                    status_text: status.canonical_reason().unwrap_or("").to_string(),
                    text: None,
                });
            }
            *self.session_id.lock() = None;
            Ok(())
        }
        .await;
        if let Err(error) = &result {
            self.emit(TransportEvent::Error(error.clone()));
        }
        result
    }

    fn kind(&self) -> TransportKind {
        TransportKind::Http
    }

    fn has_per_request_stream(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests;

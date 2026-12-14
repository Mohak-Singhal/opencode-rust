//! The GET SSE stream: opening, resumption and reconnection.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use reqwest::Method;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::super::TransportEvent;
use crate::error::{McpError, SdkErrorCode};
use crate::jsonrpc;
use crate::oauth::fetch::HttpRequest;

use super::{
    HttpTransport, INITIAL_RECONNECTION_DELAY_MS, MAX_RECONNECTION_DELAY_MS,
    MAX_RECONNECTION_RETRIES, RECONNECTION_GROW_FACTOR, SseParser, header_set, insufficient_scope,
    merge_accept,
};

#[derive(Clone, Default)]
pub(super) struct SseOptions {
    pub(super) resumption_token: Option<String>,
    pub(super) replay_message_id: Option<Value>,
    pub(super) request_cancel: Option<CancellationToken>,
    pub(super) on_stream_end: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl HttpTransport {
    /// `_startOrAuthSse`: opens the GET SSE stream (standalone, or a resumption).
    pub(super) fn start_or_auth_sse(
        self: Arc<Self>,
        options: SseOptions,
        is_auth_retry: bool,
    ) -> BoxFuture<'static, Result<(), McpError>> {
        Box::pin(async move {
            let result = self
                .clone()
                .sse_attempt(options.clone(), is_auth_retry)
                .await;
            if let Err(error) = &result
                && !self.intentional_abort(options.request_cancel.as_ref())
                && !matches!(error, McpError::Aborted(_))
            {
                self.emit(TransportEvent::Error(error.clone()));
            }
            result
        })
    }

    pub(super) async fn sse_attempt(
        self: Arc<Self>,
        options: SseOptions,
        is_auth_retry: bool,
    ) -> Result<(), McpError> {
        let mut headers = self.common_headers().await?;
        merge_accept(&mut headers, &["text/event-stream"]);
        if let Some(token) = &options.resumption_token {
            header_set(&mut headers, "last-event-id", token);
        }
        let signal = self.signal(options.request_cancel.as_ref());
        let request = HttpRequest {
            method: Method::GET,
            url: self.url.clone(),
            headers,
            body: None,
        };
        let response = self.fetch.fetch_stream(request, &signal).await?;
        let status = response.status().as_u16();
        let status_text = response
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        if !response.status().is_success() {
            if status == 401 && self.provider.is_some() {
                let headers = response.headers().clone();
                drop(response);
                self.unauthorized(&headers, is_auth_retry, status_text)
                    .await?;
                return self.clone().start_or_auth_sse(options, true).await;
            }
            if status == 403 {
                insufficient_scope(response.headers())?;
            }
            let _ = response.bytes().await;
            if status == 405 {
                if let Some(end) = &options.on_stream_end {
                    end();
                }
                return Ok(());
            }
            return Err(McpError::Http {
                code: SdkErrorCode::ClientHttpFailedToOpenStream,
                message: format!("Failed to open SSE stream: {status_text}"),
                status,
                status_text,
                text: None,
            });
        }
        self.handle_sse_stream(response, options, true);
        Ok(())
    }

    pub(super) fn reconnection_delay(&self, attempt: u32) -> Duration {
        if let Some(ms) = *self.server_retry_ms.lock() {
            return Duration::from_millis(ms);
        }
        let delay = INITIAL_RECONNECTION_DELAY_MS * RECONNECTION_GROW_FACTOR.powi(attempt as i32);
        Duration::from_millis(delay.min(MAX_RECONNECTION_DELAY_MS) as u64)
    }

    pub(super) fn schedule_reconnection(self: Arc<Self>, options: SseOptions, attempt: u32) {
        if attempt >= MAX_RECONNECTION_RETRIES {
            self.emit(TransportEvent::Error(McpError::other(format!(
                "Maximum reconnection attempts ({MAX_RECONNECTION_RETRIES}) exceeded."
            ))));
            if let Some(end) = &options.on_stream_end {
                end();
            }
            return;
        }
        let delay = self.reconnection_delay(attempt);
        let abort = self.abort_token();
        tokio::spawn(async move {
            tokio::select! {
                _ = abort.cancelled() => return,
                _ = tokio::time::sleep(delay) => {}
            }
            if self.intentional_abort(options.request_cancel.as_ref()) {
                return;
            }
            if let Err(error) = self.clone().start_or_auth_sse(options.clone(), false).await {
                if self.intentional_abort(options.request_cancel.as_ref()) {
                    return;
                }
                self.emit(TransportEvent::Error(McpError::other(format!(
                    "Failed to reconnect SSE stream: {error}"
                ))));
                self.schedule_reconnection(options, attempt + 1);
            }
        });
    }

    pub(super) fn handle_sse_stream(
        self: Arc<Self>,
        response: reqwest::Response,
        options: SseOptions,
        reconnectable: bool,
    ) {
        tokio::spawn(async move {
            let abort = self.abort_token();
            let request_cancel = options.request_cancel.clone().unwrap_or_default();
            let mut stream = response.bytes_stream();
            let mut parser = SseParser::default();
            let mut last_event_id: Option<String> = None;
            let mut has_priming = false;
            let mut received_response = false;
            let mut failure: Option<String> = None;
            loop {
                let chunk = tokio::select! {
                    _ = abort.cancelled() => return,
                    _ = request_cancel.cancelled() => return,
                    chunk = stream.next() => chunk,
                };
                let bytes = match chunk {
                    None => break,
                    Some(Err(error)) => {
                        failure = Some(McpError::from_reqwest(&error).to_string());
                        break;
                    }
                    Some(Ok(bytes)) => bytes,
                };
                for event in parser.push(&bytes) {
                    if let Some(retry) = event.retry {
                        *self.server_retry_ms.lock() = Some(retry);
                    }
                    if let Some(id) = event.id.clone().filter(|i| !i.is_empty()) {
                        last_event_id = Some(id);
                        has_priming = true;
                    }
                    if event.data.is_empty() {
                        continue;
                    }
                    if event.event.is_empty() || event.event == "message" {
                        match serde_json::from_str::<Value>(&event.data)
                            .map_err(|e| McpError::other(format!("SyntaxError: {e}")))
                            .and_then(|m| jsonrpc::validate_message(&m).map(|_| m))
                        {
                            Ok(mut message) => {
                                if jsonrpc::is_response(&message) {
                                    received_response = true;
                                    if let Some(id) = &options.replay_message_id {
                                        message["id"] = id.clone();
                                    }
                                }
                                self.emit(TransportEvent::Message(message));
                            }
                            Err(error) => self.emit(TransportEvent::Error(error)),
                        }
                    }
                }
            }
            if self.intentional_abort(options.request_cancel.as_ref()) {
                return;
            }
            if let Some(error) = failure {
                self.emit(TransportEvent::Error(McpError::other(format!(
                    "SSE stream disconnected: Error: {error}"
                ))));
            }
            let next = SseOptions {
                resumption_token: last_event_id,
                ..options.clone()
            };
            if (reconnectable || has_priming) && !received_response {
                self.schedule_reconnection(next, 0);
            } else if let Some(end) = &options.on_stream_end {
                end();
            }
        });
    }
}

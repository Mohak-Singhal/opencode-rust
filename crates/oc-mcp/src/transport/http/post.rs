//! POST requests: sending, retrying after auth, and reading JSON or SSE responses.

use std::sync::Arc;

use futures::future::BoxFuture;
use reqwest::Method;
use serde_json::Value;

use super::super::{SendOptions, TransportEvent};
use crate::error::{McpError, SdkErrorCode};
use crate::jsonrpc;
use crate::oauth::fetch::{Body, HttpRequest};

use super::{
    Headers, HttpTransport, PROTOCOL_VERSION_META_KEY, RESERVED_HEADERS, SseOptions,
    encode_param_value, header_delete, header_set, insufficient_scope, is_modern_enveloped,
    media_type, merge_accept,
};

impl HttpTransport {
    pub(super) fn send_inner(
        self: Arc<Self>,
        message: Value,
        options: SendOptions,
        is_auth_retry: bool,
    ) -> BoxFuture<'static, Result<(), McpError>> {
        Box::pin(async move {
            let result = self
                .clone()
                .send_attempt(message, options.clone(), is_auth_retry)
                .await;
            if let Err(error) = &result
                && !options
                    .request_cancel
                    .as_ref()
                    .is_some_and(|t| t.is_cancelled())
                && !matches!(error, McpError::Aborted(_))
            {
                self.emit(TransportEvent::Error(error.clone()));
            }
            result
        })
    }

    pub(super) async fn send_attempt(
        self: Arc<Self>,
        message: Value,
        options: SendOptions,
        is_auth_retry: bool,
    ) -> Result<(), McpError> {
        let is_handshake = jsonrpc::is_initialize_request(&message);
        let headers = self.post_headers(&message, &options, is_handshake).await?;
        let signal = self.signal(options.request_cancel.as_ref());
        let request = HttpRequest {
            method: Method::POST,
            url: self.url.clone(),
            headers,
            body: Some(Body::Json(message.to_string())),
        };
        let response = self.fetch.fetch_stream(request, &signal).await?;
        let status = response.status().as_u16();
        let status_text = response
            .status()
            .canonical_reason()
            .unwrap_or("")
            .to_string();
        let ok = response.status().is_success();
        if is_handshake && ok {
            *self.session_id.lock() = response
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
        if !ok {
            return self
                .clone()
                .reject_post(
                    response,
                    message,
                    options,
                    is_auth_retry,
                    status,
                    status_text,
                )
                .await;
        }
        self.clone()
            .accept_post_response(response, message, options, status)
            .await
    }

    /// Builds the POST headers: session, body-derived protocol headers and caller overrides.
    pub(super) async fn post_headers(
        &self,
        message: &Value,
        options: &SendOptions,
        is_handshake: bool,
    ) -> Result<Headers, McpError> {
        let mut headers = self.common_headers().await?;
        // Body-derived headers for modern enveloped requests.
        if jsonrpc::is_request(&message)
            && let Some(version) = message
                .get("params")
                .and_then(|p| p.get("_meta"))
                .and_then(|m| m.get(PROTOCOL_VERSION_META_KEY))
                .and_then(Value::as_str)
        {
            header_set(&mut headers, "mcp-protocol-version", version);
            let method = message["method"].as_str().unwrap_or("");
            header_set(&mut headers, "mcp-method", method);
            let params = message.get("params");
            let name = if method == "resources/read" {
                params.and_then(|p| p.get("uri")).and_then(Value::as_str)
            } else {
                params.and_then(|p| p.get("name")).and_then(Value::as_str)
            };
            if let Some(name) = name {
                header_set(&mut headers, "mcp-name", &encode_param_value(name));
            }
        }
        if is_handshake {
            header_delete(&mut headers, "mcp-session-id");
        }
        for (name, value) in &options.headers {
            if RESERVED_HEADERS.contains(&name.to_lowercase().as_str()) {
                continue;
            }
            header_set(&mut headers, name, value);
        }
        header_set(&mut headers, "content-type", "application/json");
        merge_accept(&mut headers, &["application/json", "text/event-stream"]);
        Ok(headers)
    }

    /// Handles a non-success POST response: auth retry, scope errors, enveloped JSON-RPC errors, HTTP error.
    pub(super) async fn reject_post(
        self: Arc<Self>,
        response: reqwest::Response,
        message: Value,
        options: SendOptions,
        is_auth_retry: bool,
        status: u16,
        status_text: String,
    ) -> Result<(), McpError> {
        if status == 401 && self.provider.is_some() {
            let headers = response.headers().clone();
            drop(response);
            self.unauthorized(&headers, is_auth_retry, status_text)
                .await?;
            return self.send_inner(message, options, true).await;
        }
        let response_headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        if status == 403 {
            insufficient_scope(&response_headers)?;
        }
        if status == 400
            && is_modern_enveloped(&message)
            && let Ok(parsed) = serde_json::from_str::<Value>(&text)
            && jsonrpc::validate_message(&parsed).is_ok()
            && jsonrpc::is_error_response(&parsed)
            && parsed.get("id") == message.get("id")
        {
            self.emit(TransportEvent::Message(parsed));
            return Ok(());
        }
        Err(McpError::Http {
            code: SdkErrorCode::ClientHttpNotImplemented,
            message: format!("Error POSTing to endpoint: {text}"),
            status,
            status_text,
            text: Some(text),
        })
    }

    /// Handles a success POST response: 202 acknowledgements, SSE streams and JSON bodies.
    pub(super) async fn accept_post_response(
        self: Arc<Self>,
        response: reqwest::Response,
        message: Value,
        options: SendOptions,
        status: u16,
    ) -> Result<(), McpError> {
        if status == 202 {
            drop(response);
            if jsonrpc::is_initialized_notification(&message) {
                let this = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = this
                        .clone()
                        .start_or_auth_sse(SseOptions::default(), false)
                        .await
                    {
                        this.emit(TransportEvent::Error(error));
                    }
                });
            }
            return Ok(());
        }
        let has_requests = jsonrpc::is_request(&message);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        if !has_requests {
            let _ = response.bytes().await;
            return Ok(());
        }
        match media_type(content_type.as_deref()).as_deref() {
            Some("text/event-stream") => {
                self.clone().handle_sse_stream(
                    response,
                    SseOptions {
                        request_cancel: options.request_cancel.clone(),
                        on_stream_end: options.on_stream_end.clone(),
                        ..Default::default()
                    },
                    false,
                );
                Ok(())
            }
            Some("application/json") => {
                let body = response
                    .bytes()
                    .await
                    .map_err(|e| McpError::from_reqwest(&e))?;
                let data: Value = serde_json::from_slice(&body)
                    .map_err(|e| McpError::other(format!("SyntaxError: {e}")))?;
                let messages = match data {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                for msg in &messages {
                    jsonrpc::validate_message(msg)?;
                }
                for msg in messages {
                    self.emit(TransportEvent::Message(msg));
                }
                Ok(())
            }
            _ => {
                let _ = response.bytes().await;
                Err(McpError::sdk(
                    SdkErrorCode::ClientHttpUnexpectedContent,
                    format!(
                        "Unexpected content type: {}",
                        content_type.as_deref().unwrap_or("null")
                    ),
                ))
            }
        }
    }
}

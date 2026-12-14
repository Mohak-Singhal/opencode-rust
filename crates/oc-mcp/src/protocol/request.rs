//! Outbound requests: the `_meta` envelope, notifications, request/response correlation with
//! timeouts and cancellation, and modern-era `input_required` decoding.

use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::error::{McpError, SdkErrorCode, codes};
use crate::jsonrpc;
use crate::transport::SendOptions;

use super::{
    CLIENT_CAPABILITIES_META_KEY, CLIENT_INFO_META_KEY, Client, DEFAULT_REQUEST_TIMEOUT,
    INPUT_REQUIRED_MAX_ROUNDS, PROTOCOL_VERSION_META_KEY, Pending, REQUEST_STATE_ONLY_LEG_PACING,
    RequestOptions, is_modern,
};

impl Client {
    pub(super) fn envelope(&self) -> Option<Value> {
        let version = self.negotiated.read().clone()?;
        if !is_modern(&version) {
            return None;
        }
        Some(json!({
            PROTOCOL_VERSION_META_KEY: version,
            CLIENT_INFO_META_KEY: self.config.client_info,
            CLIENT_CAPABILITIES_META_KEY: self.capabilities,
        }))
    }

    fn with_envelope(&self, mut message: Value) -> Value {
        let Some(envelope) = self.envelope() else {
            return message;
        };
        let mut params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let mut meta = envelope.as_object().cloned().unwrap_or_default();
        if let Some(existing) = params.get("_meta").and_then(Value::as_object) {
            for (k, v) in existing {
                meta.insert(k.clone(), v.clone());
            }
        }
        params["_meta"] = Value::Object(meta);
        message["params"] = params;
        message
    }

    /// Sends a notification (`Protocol.notification`).
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<(), McpError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(McpError::sdk(SdkErrorCode::NotConnected, "Not connected"));
        }
        let mut message = json!({"jsonrpc": "2.0", "method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        self.transport
            .send(self.with_envelope(message), SendOptions::default())
            .await
    }

    /// Sends a request and returns its `result` (era-decoded). JSON-RPC errors become
    /// [`McpError::Protocol`].
    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        options: &RequestOptions,
    ) -> Result<Value, McpError> {
        let raw = self.request_raw(method, params.clone(), options).await?;
        if !self.is_modern() {
            return Ok(raw);
        }
        self.decode_modern(method, params, raw, options).await
    }

    async fn decode_modern(
        &self,
        method: &str,
        params: Option<Value>,
        mut raw: Value,
        options: &RequestOptions,
    ) -> Result<Value, McpError> {
        let mut rounds = 0;
        loop {
            let Some(obj) = raw.as_object() else {
                return Err(McpError::sdk(
                    SdkErrorCode::InvalidResult,
                    format!("Invalid result for {method}: not an object"),
                ));
            };
            match obj.get("resultType") {
                None => {
                    return Err(McpError::sdk(
                        SdkErrorCode::InvalidResult,
                        format!(
                            "Invalid result for {method}: missing required resultType — servers implementing protocol revision 2026-07-28 MUST include it (the absent-means-complete bridge applies only to earlier-revision servers)"
                        ),
                    ));
                }
                Some(Value::String(t)) if t == "complete" => {
                    let mut lifted = obj.clone();
                    lifted.remove("resultType");
                    return Ok(Value::Object(lifted));
                }
                Some(Value::String(t)) if t == "input_required" => {
                    let input_requests = obj
                        .get("inputRequests")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    let request_state = obj
                        .get("requestState")
                        .and_then(Value::as_str)
                        .map(String::from);
                    if input_requests.is_empty() && request_state.is_none() {
                        return Err(McpError::sdk(
                            SdkErrorCode::InvalidResult,
                            format!(
                                "Invalid result for {method}: input_required carries neither inputRequests nor requestState (every input_required result must include at least one of the two)"
                            ),
                        ));
                    }
                    rounds += 1;
                    if rounds > INPUT_REQUIRED_MAX_ROUNDS {
                        return Err(McpError::sdk(
                            SdkErrorCode::InputRequiredRoundsExceeded,
                            format!(
                                "Multi-round-trip request '{method}' still required input after {INPUT_REQUIRED_MAX_ROUNDS} rounds (inputRequired.maxRounds)"
                            ),
                        ));
                    }
                    let mut responses = Map::new();
                    if input_requests.is_empty() {
                        tokio::time::sleep(REQUEST_STATE_ONLY_LEG_PACING).await;
                    }
                    for (key, entry) in input_requests {
                        let Some(inner) = entry.get("method").and_then(Value::as_str) else {
                            return Err(McpError::sdk(
                                SdkErrorCode::InvalidResult,
                                format!(
                                    "Invalid input request '{key}': each inputRequests entry must be an embedded request object with a method"
                                ),
                            ));
                        };
                        if !matches!(
                            inner,
                            "elicitation/create" | "sampling/createMessage" | "roots/list"
                        ) {
                            return Err(McpError::sdk(
                                SdkErrorCode::InvalidResult,
                                format!(
                                    "Invalid input request '{key}': '{inner}' is not an embedded request the 2026-07-28 revision defines (expected elicitation/create, sampling/createMessage, or roots/list)"
                                ),
                            ));
                        }
                        let inner_params = entry.get("params").cloned().unwrap_or(Value::Null);
                        let cancel = options.cancel.clone().unwrap_or_default();
                        match self
                            .dispatch_request(
                                inner,
                                inner_params,
                                cancel,
                                options.elicitation.clone(),
                            )
                            .await
                        {
                            None => {
                                return Err(McpError::sdk(
                                    SdkErrorCode::CapabilityNotSupported,
                                    format!(
                                        "Cannot fulfil input request '{key}': no handler is registered for '{inner}' on this client. Declare the corresponding capability and register a handler, or handle input_required results manually."
                                    ),
                                ));
                            }
                            Some(Ok(value)) => {
                                responses.insert(key, value);
                            }
                            Some(Err((code, message))) => {
                                return Err(McpError::Protocol {
                                    code,
                                    message,
                                    data: None,
                                });
                            }
                        }
                    }
                    let mut retry = params.clone().unwrap_or_else(|| json!({}));
                    if !responses.is_empty() {
                        retry["inputResponses"] = Value::Object(responses);
                    }
                    if let Some(state) = request_state {
                        retry["requestState"] = json!(state);
                    }
                    raw = self.request_raw(method, Some(retry), options).await?;
                }
                Some(Value::String(other)) => {
                    return Err(McpError::sdk(
                        SdkErrorCode::UnsupportedResultType,
                        format!("Unsupported result type '{other}' for {method}"),
                    ));
                }
                Some(_) => {
                    return Err(McpError::sdk(
                        SdkErrorCode::InvalidResult,
                        format!("Invalid result for {method}: non-string resultType"),
                    ));
                }
            }
        }
    }

    async fn request_raw(
        &self,
        method: &str,
        params: Option<Value>,
        options: &RequestOptions,
    ) -> Result<Value, McpError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(McpError::other("Not connected"));
        }
        if let Some(cancel) = &options.cancel
            && cancel.is_cancelled()
        {
            return Err(McpError::sdk(
                SdkErrorCode::RequestTimeout,
                "AbortError: This operation was aborted",
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut message = json!({"method": method});
        if let Some(params) = params {
            message["params"] = params;
        }
        message["jsonrpc"] = json!("2.0");
        message["id"] = json!(id);
        if options.progress {
            self.progress.lock().insert(id);
            let mut params = message.get("params").cloned().unwrap_or_else(|| json!({}));
            let mut meta = params
                .get("_meta")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            meta.insert("progressToken".into(), json!(id));
            params["_meta"] = Value::Object(meta);
            message["params"] = params;
        }
        let message = self.with_envelope(message);
        let key = jsonrpc::id_key(&json!(id));
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .insert(key.clone(), Pending::Response(tx));
        if let Some(on_request_id) = &options.on_request_id {
            on_request_id(id);
        }
        let per_request = self.is_modern() && self.transport.has_per_request_stream();
        let request_cancel = per_request.then(CancellationToken::new);
        let send_options = SendOptions {
            request_cancel: request_cancel.clone(),
            ..Default::default()
        };
        let transport = self.transport.clone();
        let (send_err_tx, send_err_rx) = oneshot::channel::<McpError>();
        tokio::spawn(async move {
            if let Err(error) = transport.send(message, send_options).await {
                let _ = send_err_tx.send(error);
            }
        });
        let timeout = options.timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT);
        let cancel = options.cancel.clone().unwrap_or_default();
        let outcome = tokio::select! {
            response = rx => match response {
                Ok(response) => Ok(response),
                Err(_) => Err(McpError::connection_closed()),
            },
            Ok(error) = send_err_rx => Err(error),
            _ = tokio::time::sleep(timeout) => {
                self.cancel_request(id, &McpError::request_timeout().to_js_string(), request_cancel.as_ref()).await;
                Err(McpError::request_timeout())
            }
            _ = cancel.cancelled() => {
                self.cancel_request(id, "AbortError: This operation was aborted", request_cancel.as_ref()).await;
                Err(McpError::sdk(SdkErrorCode::RequestTimeout, "AbortError: This operation was aborted"))
            }
        };
        self.pending.lock().remove(&key);
        self.progress.lock().remove(&id);
        let response = outcome?;
        if let Some(error) = response.get("error") {
            return Err(McpError::from_rpc_error(
                error
                    .get("code")
                    .and_then(Value::as_i64)
                    .unwrap_or(codes::INTERNAL_ERROR),
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                error.get("data").cloned(),
            ));
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn cancel_request(
        &self,
        id: i64,
        reason: &str,
        request_cancel: Option<&CancellationToken>,
    ) {
        self.progress.lock().remove(&id);
        match request_cancel {
            Some(token) => token.cancel(),
            None => {
                let notification = self.with_envelope(json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": {"requestId": id, "reason": reason}
                }));
                if let Err(error) = self
                    .transport
                    .send(notification, SendOptions::default())
                    .await
                {
                    self.on_error(&McpError::other(format!(
                        "Failed to send cancellation: {}",
                        error.to_js_string()
                    )));
                }
            }
        }
    }
}

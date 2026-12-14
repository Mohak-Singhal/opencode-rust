//! Inbound traffic: message routing, notifications (list-changed and events), close/error callbacks
//! and server-initiated requests (`ping`, `roots/list`, `elicitation/create`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::error::{McpError, codes};
use crate::jsonrpc;
use crate::transport::SendOptions;

use super::{
    Client, EVENTS_EXTENSION, ElicitationHandler, EventNotification, Pending,
    SUBSCRIPTION_ID_META_KEY,
};

impl Client {
    pub(super) fn on_error(&self, error: &McpError) {
        let callback = self.callbacks.read().on_error.clone();
        if let Some(callback) = callback {
            callback(error);
        }
    }

    pub(super) fn on_close(&self) {
        if !self.connected.swap(false, Ordering::SeqCst) {
            return;
        }
        let pending: Vec<_> = self.pending.lock().drain().collect();
        self.progress.lock().clear();
        self.event_streams.lock().clear();
        let handlers: Vec<_> = self.handlers.lock().drain().collect();
        let callback = self.callbacks.read().on_close.clone();
        if let Some(callback) = callback {
            callback();
        }
        // Dropping the senders fails every pending request with "Connection closed".
        drop(pending);
        for (_, token) in handlers {
            token.cancel();
        }
    }

    pub(super) fn on_message(self: &Arc<Self>, message: Value) {
        if jsonrpc::is_response(&message) {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            if let Some((listen_id, _)) = self.listen.lock().as_ref()
                && id.as_str() == Some(listen_id.as_str())
            {
                // The server ended the subscription.
                return;
            }
            let key = jsonrpc::id_key(&id);
            if let Some(n) = id.as_i64() {
                self.progress.lock().remove(&n);
            }
            match self.pending.lock().remove(&key) {
                Some(Pending::Response(sender)) => {
                    let _ = sender.send(message);
                }
                None => self.on_error(&McpError::other(format!(
                    "Received a response for an unknown message ID: {}",
                    serde_json::to_string(&message).unwrap_or_default()
                ))),
            }
        } else if jsonrpc::is_request(&message) {
            if self.is_modern() {
                let method = message["method"].as_str().unwrap_or("");
                self.on_error(&McpError::other(format!(
                    "Dropped inbound request '{method}': not servable on this connection's protocol era"
                )));
                return;
            }
            let this = self.clone();
            tokio::spawn(async move { this.on_request(message).await });
        } else if jsonrpc::is_notification(&message) {
            self.on_notification(message);
        }
    }

    fn on_notification(self: &Arc<Self>, message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_string();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method.as_str() {
            "notifications/cancelled" => {
                if let Some(id) = params.get("requestId")
                    && let Some(token) = self.handlers.lock().get(&jsonrpc::id_key(id))
                {
                    token.cancel();
                }
            }
            "notifications/progress" => {
                let token = params
                    .get("progressToken")
                    .and_then(|t| t.as_i64().or_else(|| t.as_str()?.parse().ok()));
                if token.is_none_or(|t| !self.progress.lock().contains(&t)) {
                    self.on_error(&McpError::other(format!(
                        "Received a progress notification for an unknown token: {}",
                        serde_json::to_string(&message).unwrap_or_default()
                    )));
                }
            }
            "notifications/subscriptions/acknowledged" => {
                let id = params
                    .get("_meta")
                    .and_then(|m| m.get(SUBSCRIPTION_ID_META_KEY))
                    .and_then(Value::as_str);
                let mut listen = self.listen.lock();
                if let Some((listen_id, ack)) = listen.as_mut()
                    && Some(listen_id.as_str()) == id
                    && let Some(ack) = ack.take()
                {
                    let _ = ack.send(());
                }
            }
            "notifications/tools/list_changed" => {
                if self.list_changed.read().0
                    && let Some(cb) = self.callbacks.read().tools.clone()
                {
                    cb();
                }
            }
            "notifications/prompts/list_changed" => {
                if self.list_changed.read().1
                    && let Some(cb) = self.callbacks.read().prompts.clone()
                {
                    cb();
                }
            }
            "notifications/resources/list_changed" => {
                if self.list_changed.read().2
                    && let Some(cb) = self.callbacks.read().resources.clone()
                {
                    cb();
                }
            }
            "notifications/events/list_changed" => {
                if self.list_changed.read().3 {
                    self.event_list_generation.fetch_add(1, Ordering::Relaxed);
                }
            }
            method if self.config.events && method.starts_with("notifications/events/") => {
                self.on_event_notification(method, &params);
            }
            "notifications/elicitation/complete" => {
                if let (Some(handler), Some(id)) = (
                    self.config.elicitation.clone(),
                    params.get("elicitationId").and_then(Value::as_str),
                ) {
                    let server = self.config.server.clone();
                    let id = id.to_string();
                    tokio::spawn(async move { handler.complete(&server, &id).await });
                }
            }
            _ => {}
        }
    }

    /// Routes a `notifications/events/*` notification to the stream its subscription id names. Notifications whose
    /// params do not match the extension's schema are dropped.
    fn on_event_notification(&self, method: &str, params: &Value) {
        let id = match params
            .get("_meta")
            .and_then(|m| m.get(SUBSCRIPTION_ID_META_KEY))
        {
            Some(Value::String(id)) => id.clone(),
            Some(Value::Number(id)) => id.to_string(),
            _ => return,
        };
        let cursor = match params.get("cursor") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(cursor)) => Ok(Some(cursor.clone())),
            Some(_) => Err(()),
        };
        let text = |key: &str| params.get(key).and_then(Value::as_str).map(String::from);
        let error = || {
            let error = params.get("error")?;
            (error.get("code").is_some_and(Value::is_number)
                && error.get("message").is_some_and(Value::is_string))
            .then(|| {
                let mut out = Map::new();
                out.insert("code".into(), error["code"].clone());
                out.insert("message".into(), error["message"].clone());
                if let Some(data) = error.get("data") {
                    out.insert("data".into(), data.clone());
                }
                Value::Object(out)
            })
        };
        let notification = match method {
            "notifications/events/active" => match (cursor, params.get("truncated")) {
                (Ok(cursor), None | Some(Value::Bool(_))) => Some(EventNotification::Active {
                    cursor,
                    truncated: params.get("truncated") == Some(&Value::Bool(true)),
                }),
                _ => None,
            },
            "notifications/events/event" => match (
                cursor,
                text("eventId"),
                text("name"),
                text("timestamp"),
                params.get("data"),
            ) {
                (Ok(cursor), Some(event_id), Some(name), Some(timestamp), Some(data)) => {
                    Some(EventNotification::Event {
                        event_id,
                        name,
                        timestamp,
                        data: data.clone(),
                        cursor,
                    })
                }
                _ => None,
            },
            "notifications/events/heartbeat" => cursor
                .ok()
                .map(|cursor| EventNotification::Heartbeat { cursor }),
            "notifications/events/error" => error().map(|error| EventNotification::Error { error }),
            "notifications/events/terminated" => {
                error().map(|error| EventNotification::Terminated { error })
            }
            _ => None,
        };
        let Some(notification) = notification else {
            self.on_error(&McpError::other(format!("Invalid params for {method}")));
            return;
        };
        if let Some(stream) = self.event_streams.lock().get(&id) {
            let _ = stream.send(notification);
        }
    }

    /// Routes the event notifications that name request `id` to `sender` until [`Client::close_event_stream`].
    pub fn open_event_stream(&self, id: i64, sender: mpsc::UnboundedSender<EventNotification>) {
        self.event_streams.lock().insert(id.to_string(), sender);
    }

    pub fn close_event_stream(&self, id: i64) {
        self.event_streams.lock().remove(&id.to_string());
    }

    /// Whether the connection declared MCP Events and the server offers them (`capabilities.extensions`).
    pub fn offers_events(&self) -> bool {
        self.config.events
            && self
                .server_capabilities
                .read()
                .as_ref()
                .and_then(|c| c.get("extensions"))
                .and_then(|e| e.get(EVENTS_EXTENSION))
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
    }

    async fn on_request(self: Arc<Self>, message: Value) {
        let id = message["id"].clone();
        let method = message["method"].as_str().unwrap_or("").to_string();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let token = CancellationToken::new();
        self.handlers
            .lock()
            .insert(jsonrpc::id_key(&id), token.clone());
        let result = self
            .dispatch_request(&method, params, token.clone(), None)
            .await;
        self.handlers.lock().remove(&jsonrpc::id_key(&id));
        if token.is_cancelled() {
            return;
        }
        let response = match result {
            Some(Ok(result)) => json!({"result": result, "jsonrpc": "2.0", "id": id}),
            Some(Err((code, message))) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
            None => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": codes::METHOD_NOT_FOUND, "message": "Method not found"}})
            }
        };
        if let Err(error) = self.transport.send(response, SendOptions::default()).await {
            self.on_error(&McpError::other(format!(
                "Failed to send response: {}",
                error.to_js_string()
            )));
        }
    }

    /// Runs a server→client request locally. `None` = method not found. `caller` is the elicitation handler the
    /// request that caused it brought along, which wins over the connection's.
    pub(super) async fn dispatch_request(
        &self,
        method: &str,
        params: Value,
        cancel: CancellationToken,
        caller: Option<Arc<dyn ElicitationHandler>>,
    ) -> Option<Result<Value, (i64, String)>> {
        match method {
            "ping" => Some(Ok(json!({}))),
            "roots/list" if !self.config.without_roots => {
                Some(Ok(json!({"roots": [{"uri": self.config.root_uri}]})))
            }
            "elicitation/create" => {
                self.config.elicitation.as_ref()?;
                let handler = caller.or_else(|| self.config.elicitation.clone())?;
                Some(self.elicit(handler, params, cancel).await)
            }
            _ => None,
        }
    }

    async fn elicit(
        &self,
        handler: Arc<dyn ElicitationHandler>,
        mut params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, (i64, String)> {
        if !params.is_object() {
            return Err((
                codes::INVALID_PARAMS,
                "Invalid elicitation request: expected object".into(),
            ));
        }
        if params.get("mode").is_none() {
            params["mode"] = json!("form");
        }
        let mode = params["mode"].as_str().unwrap_or("form").to_string();
        if mode == "form" && !params.get("requestedSchema").is_some_and(Value::is_object) {
            return Err((
                codes::INVALID_PARAMS,
                "Invalid elicitation request: requestedSchema is required".into(),
            ));
        }
        if mode == "url" && !params.get("url").is_some_and(Value::is_string) {
            return Err((
                codes::INVALID_PARAMS,
                "Invalid elicitation request: url is required".into(),
            ));
        }
        let result = handler
            .create(&self.config.server, params.clone(), cancel)
            .await
            .map_err(|message| (codes::INTERNAL_ERROR, message))?;
        let action = result.get("action").and_then(Value::as_str).unwrap_or("");
        if !matches!(action, "accept" | "decline" | "cancel") {
            return Err((
                codes::INVALID_PARAMS,
                format!("Invalid elicitation result: invalid action {action:?}"),
            ));
        }
        Ok(result)
    }
}

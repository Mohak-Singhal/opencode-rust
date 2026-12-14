//! MCP manager events operations.

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::types::{McpEvent, Status};

use super::{
    EVENT_REOPEN_CAP, Followed, ManagerError, McpManager, SubscribeError, Subscription,
    SubscriptionStatus, canonical_json,
};

impl McpManager {
    /// The `{server}` payload helper for bus bridges.
    pub fn event_payload(event: &McpEvent) -> Value {
        json!({"server": event.server()})
    }

    // ---- MCP Events (experimental) ------------------------------------------------------------

    /// Runs `work` for as long as this Location's MCP service lives: [`McpManager::shutdown`] stops it, as closing
    /// the Location's plugin scope interrupts what a tool forked into it upstream (the MCP event watches).
    pub fn spawn_scoped(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        if self.closing() {
            return;
        }
        let mut scoped = self.inner.scoped.lock();
        scoped.retain(|task| !task.is_finished());
        scoped.push(tokio::spawn(work));
    }

    /// MCP Events offered by a connected server when this manager declares the extension.
    pub async fn events(
        &self,
        server: &str,
    ) -> Result<Option<crate::events::Events>, ManagerError> {
        let entry = self.require(server)?;
        entry.await_startup().await;
        if !self.inner.options.mcp_events {
            return Ok(None);
        }
        Ok(entry
            .connection()
            .as_ref()
            .and_then(crate::events::Events::of))
    }

    /// Follows an event type of a server, publishing each event as `experimental.mcp.event` while the server is
    /// connected, and resuming from the last cursor after a reconnect or a broken stream. Its status changes
    /// publish `experimental.mcp.subscription.changed`. Subscribing again to the same server, name and arguments
    /// returns the existing subscription. An ended one stays until unsubscribed. `cursor`: where to start; `None`
    /// starts from now.
    pub async fn subscribe_events(
        &self,
        server: &str,
        name: &str,
        arguments: Option<Value>,
        cursor: Option<String>,
    ) -> Result<Subscription, SubscribeError> {
        if !self.inner.options.mcp_events {
            return Err(SubscribeError::EventsUnavailable {
                server: server.to_string(),
                message: "MCP Events are disabled for this manager.".into(),
            });
        }
        if self.entry(server).is_none() {
            return Err(SubscribeError::NotFound(server.to_string()));
        }
        let key = json!([server, name, arguments.clone().unwrap_or_else(|| json!({}))]);
        let digest = <sha2::Sha256 as sha2::Digest>::digest(canonical_json(&key).as_bytes());
        let id = format!("mcpsub_{}", &hex::encode(digest)[..24]);
        let view = {
            let mut followed = self.inner.followed.lock();
            let subs = followed.entry(server.to_string()).or_default();
            let existing = subs.get(&id).map(|sub| sub.lock().0.clone());
            if let Some(existing) = &existing
                && !matches!(existing.status, SubscriptionStatus::Ended { .. })
            {
                return Ok(existing.clone());
            }
            let view = Subscription {
                id: id.clone(),
                server: server.to_string(),
                name: name.to_string(),
                arguments,
                status: SubscriptionStatus::Pending,
                cursor: cursor.or_else(|| existing.and_then(|e| e.cursor)),
            };
            subs.insert(id.clone(), Arc::new(Mutex::new((view.clone(), false))));
            view
        };
        self.publish(McpEvent::ExperimentalSubscriptionChanged { id });
        self.follows(server).await;
        Ok(self
            .event_subscriptions()
            .into_iter()
            .find(|s| s.id == view.id)
            .unwrap_or(view))
    }

    /// Experimental: stops following a subscription.
    pub fn unsubscribe_events(&self, id: &str) {
        let removed = self
            .inner
            .followed
            .lock()
            .values_mut()
            .any(|subs| subs.shift_remove(id).is_some());
        if !removed {
            return;
        }
        if let Some(stream) = self.inner.streams.lock().remove(id) {
            stream.abort();
        }
        self.publish(McpEvent::ExperimentalSubscriptionChanged { id: id.to_string() });
    }

    /// Experimental: every subscription, with its status.
    pub fn event_subscriptions(&self) -> Vec<Subscription> {
        self.inner
            .followed
            .lock()
            .values()
            .flat_map(|subs| {
                subs.values()
                    .map(|sub| sub.lock().0.clone())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn set_status(&self, sub: &Followed, status: SubscriptionStatus) {
        let id = {
            let mut sub = sub.lock();
            if sub.0.status.kind() == status.kind() {
                return;
            }
            sub.0.status = status;
            sub.0.id.clone()
        };
        self.publish(McpEvent::ExperimentalSubscriptionChanged { id });
    }

    fn receive(&self, sub: &Followed, message: crate::events::EventMessage) {
        use crate::events::EventMessage;
        match message {
            EventMessage::Error { error } => {
                let (server, name) = {
                    let sub = sub.lock();
                    (sub.0.server.clone(), sub.0.name.clone())
                };
                tracing::warn!(server = %server, name = %name, code = ?error.get("code"), "mcp event stream error");
            }
            EventMessage::Heartbeat { cursor } => sub.lock().0.cursor = cursor,
            EventMessage::Active { cursor, truncated } => {
                {
                    let mut sub = sub.lock();
                    sub.1 |= cursor.is_some() && truncated;
                    sub.0.cursor = cursor;
                }
                self.set_status(sub, SubscriptionStatus::Active);
            }
            EventMessage::Event {
                event_id,
                timestamp,
                data,
                cursor,
                ..
            } => {
                let mut payload = {
                    let sub = sub.lock();
                    json!({
                        "id": sub.0.id, "server": sub.0.server, "name": sub.0.name, "eventId": event_id,
                        "timestamp": timestamp, "data": data, "cursor": cursor,
                    })
                };
                if sub.lock().1 {
                    payload["truncated"] = json!(true);
                }
                // The cursor moves past the event only once it is published.
                self.publish(McpEvent::ExperimentalEvent { data: payload });
                let mut sub = sub.lock();
                sub.0.cursor = cursor;
                sub.1 = false;
            }
        }
    }

    /// Streams until the server terminates or rejects the subscription. A clean close reopens like a broken stream;
    /// only a confirmed open resets the delay.
    async fn follow(self, sub: Followed, events: crate::events::Events) {
        use crate::events::{EventMessage, EventStreamError, StreamInput};
        let mut delay = std::time::Duration::from_secs(1);
        loop {
            let (server, input) = {
                let sub = sub.lock();
                let view = &sub.0;
                let input = StreamInput {
                    name: view.name.clone(),
                    arguments: view.arguments.clone(),
                    cursor: Some(view.cursor.clone()),
                    max_age_ms: None,
                };
                (view.server.clone(), input)
            };
            let mut stream = events.stream(input);
            let error = loop {
                match stream.next().await {
                    Ok(Some(message)) => {
                        if matches!(message, EventMessage::Active { .. }) {
                            delay = std::time::Duration::from_secs(1);
                        }
                        self.receive(&sub, message);
                    }
                    Ok(None) => {
                        break EventStreamError::Broken(format!(
                            "MCP server {server} closed the event stream"
                        ));
                    }
                    Err(error) => break error,
                }
            };
            drop(stream);
            match error {
                EventStreamError::Rejected { code, message, .. } => {
                    let error = json!({ "code": code, "message": message });
                    return self.set_status(
                        &sub,
                        SubscriptionStatus::Ended {
                            reason: "rejected".into(),
                            error: Some(error),
                        },
                    );
                }
                EventStreamError::Terminated { code, message, .. } => {
                    let error = json!({ "code": code, "message": message });
                    return self.set_status(
                        &sub,
                        SubscriptionStatus::Ended {
                            reason: "terminated".into(),
                            error: Some(error),
                        },
                    );
                }
                EventStreamError::Broken(_) => self.set_status(&sub, SubscriptionStatus::Pending),
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(EVENT_REOPEN_CAP);
        }
    }

    /// Starts or stops a server's subscriptions to match its status; runs on every status change.
    pub(super) async fn follows(&self, server: &str) {
        let _guard = self.inner.follows_lock.lock().await;
        if self.closing() {
            return;
        }
        let entry = self.entry(server);
        let client = entry
            .as_ref()
            .filter(|e| e.status() == Status::Connected)
            .and_then(|e| e.connection());
        let events = client.as_ref().and_then(crate::events::Events::of);
        let subs: Vec<Followed> = self
            .inner
            .followed
            .lock()
            .get(server)
            .map(|subs| subs.values().cloned().collect())
            .unwrap_or_default();
        for sub in subs {
            let (id, ended) = {
                let sub = sub.lock();
                (
                    sub.0.id.clone(),
                    matches!(sub.0.status, SubscriptionStatus::Ended { .. }),
                )
            };
            if ended {
                continue;
            }
            if let Some(events) = &events {
                let mut streams = self.inner.streams.lock();
                if streams.get(&id).is_none_or(|s| s.is_finished()) {
                    streams.insert(
                        id,
                        tokio::spawn(self.clone().follow(sub.clone(), events.clone())),
                    );
                }
                continue;
            }
            if let Some(stream) = self.inner.streams.lock().remove(&id) {
                stream.abort();
            }
            let unavailable = entry
                .as_ref()
                .is_none_or(|e| e.status() == Status::Disabled)
                || client.is_some();
            self.set_status(
                &sub,
                if unavailable {
                    SubscriptionStatus::Ended {
                        reason: "unavailable".into(),
                        error: None,
                    }
                } else {
                    SubscriptionStatus::Pending
                },
            );
        }
    }
}

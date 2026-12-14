//! The MCP servers an ACP client attached to a session (`acp/sessions.ts` `McpState`, v2.4.3 #66631).
//!
//! A Location shutdown drops the MCP servers added to it, so the adapter keeps both the servers each session asked
//! for and the ones the server currently holds, clears the latter on `location.shutdown`, and adds them again before
//! the next prompt.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::protocol::{R, classify, fs_resolve, s};
use super::Agent;
use crate::client::Req;

/// Per session: what the client asked for (in first-seen order) and what the server was last told.
#[derive(Default)]
pub(super) struct McpState {
    servers: IndexMap<String, Value>,
    registered: IndexMap<String, Value>,
}

/// `mcpConfig`: the `experimental.mcp.add` config for an ACP `McpServer`.
fn mcp_config(server: &Value) -> Value {
    let pairs = |key: &str| -> Map<String, Value> {
        server
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|e| (s(e, "name").to_string(), e.get("value").cloned().unwrap_or(Value::Null)))
                    .collect()
            })
            .unwrap_or_default()
    };
    if server.get("type").is_some() {
        return json!({"type": "remote", "url": server.get("url"), "headers": pairs("headers"), "oauth": false});
    }
    let mut command = vec![server.get("command").cloned().unwrap_or(Value::Null)];
    command.extend(server.get("args").and_then(Value::as_array).cloned().unwrap_or_default());
    json!({"type": "local", "command": command, "environment": pairs("env")})
}

impl Agent {
    /// `registerMcp`: remembers `servers`, then adds every remembered server the server does not hold as configured.
    pub(super) async fn register_mcp(&self, id: &str, cwd: &str, servers: &[Value]) -> R<()> {
        let pending = self.remember_mcp(id, servers);
        for (index, (name, config)) in pending.iter().enumerate() {
            let added = self
                .client
                .call(
                    "experimental.mcp.add",
                    Req::new().path("server", name).location(cwd).body(json!({"config": config})),
                )
                .await;
            if let Err(e) = added {
                // Upstream adds concurrently; here the failed server and those not tried yet stay unregistered.
                self.forget_registered(id, &pending[index..]);
                return Err(classify(e));
            }
        }
        Ok(())
    }

    fn forget_registered(&self, id: &str, servers: &[(String, Value)]) {
        if let Some(state) = self.mcp.lock().get_mut(id) {
            for (name, _) in servers {
                state.registered.shift_remove(name);
            }
        }
    }

    /// Records `servers` and marks the ones to add as registered; returns those, in order.
    fn remember_mcp(&self, id: &str, servers: &[Value]) -> Vec<(String, Value)> {
        let mut map = self.mcp.lock();
        let state = map.entry(id.to_string()).or_default();
        for server in servers {
            state.servers.insert(s(server, "name").to_string(), mcp_config(server));
        }
        let pending: Vec<(String, Value)> = state
            .servers
            .iter()
            .filter(|(name, config)| state.registered.get(*name) != Some(*config))
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect();
        for (name, config) in &pending {
            state.registered.insert(name.clone(), config.clone());
        }
        pending
    }

    /// `restoreMcp`: adds the session's MCP servers again after its Location was shut down.
    pub(super) async fn restore_mcp(&self, id: &str, cwd: &str) -> R<()> {
        if !self.mcp.lock().contains_key(id) {
            return Ok(());
        }
        self.register_mcp(id, cwd, &[]).await
    }

    /// `location.shutdown`: the sessions attached under `directory` (every session when the event names none) lose
    /// their registered servers.
    pub(super) fn location_shutdown(&self, directory: Option<&str>) {
        let target = directory.map(fs_resolve);
        let cwds: Vec<(String, String)> = self
            .sessions
            .lock()
            .iter()
            .map(|(id, attached)| (id.clone(), attached.cwd.clone()))
            .collect();
        let mut map = self.mcp.lock();
        for (id, cwd) in cwds {
            if target.as_ref().is_none_or(|t| fs_resolve(&cwd) == *t)
                && let Some(state) = map.get_mut(&id)
            {
                state.registered.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{McpState, mcp_config};

    #[test]
    fn local_and_remote_configs() {
        let local = json!({"name": "fs", "command": "node", "args": ["a.js"], "env": [{"name": "K", "value": "v"}]});
        assert_eq!(
            mcp_config(&local),
            json!({"type": "local", "command": ["node", "a.js"], "environment": {"K": "v"}})
        );
        let remote = json!({"type": "http", "name": "web", "url": "https://x", "headers": [{"name": "A", "value": "b"}]});
        assert_eq!(
            mcp_config(&remote),
            json!({"type": "remote", "url": "https://x", "headers": {"A": "b"}, "oauth": false})
        );
    }

    #[test]
    fn cleared_registrations_are_pending_again() {
        let mut state = McpState::default();
        state.servers.insert("fs".into(), json!({"type": "local"}));
        state.registered.insert("fs".into(), json!({"type": "local"}));
        state.registered.clear();
        assert!(state.servers.iter().any(|(name, config)| state.registered.get(name) != Some(config)));
    }
}

//! Pending tool calls and the in-process MCP tool server the CLI calls back into.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::{MCP_PROTOCOL, MCP_SUPPORTED};
use crate::claude_agent::convert::ToolResult;
use crate::claude_agent::{convert, js};

// ---------------------------------------------------------------------------------------------
// Pending tool calls (`tools/pending.ts`)
// ---------------------------------------------------------------------------------------------

pub(super) struct Call {
    pub(super) name: String,
    pub(super) result: watch::Sender<Option<ToolResult>>,
}

#[derive(Default)]
pub(super) struct PendingInner {
    pub(super) calls: HashMap<String, Call>,
    pub(super) replacements: HashMap<String, Vec<Value>>,
    pub(super) next: Option<String>,
}

/// Claude's calls of OpenCode tools: announced by the assistant message and the PreToolUse hook,
/// executed by `tools/call` (which waits for OpenCode's result from the next step), and finished by
/// the PostToolUse hook (which can replace the result with content blocks).
#[derive(Default)]
pub struct PendingTools {
    pub(super) inner: Mutex<PendingInner>,
}

impl PendingTools {
    pub fn new() -> Arc<PendingTools> {
        Arc::new(PendingTools::default())
    }

    pub(super) fn expect_locked(
        inner: &mut PendingInner,
        id: &str,
        name: &str,
    ) -> Result<watch::Receiver<Option<ToolResult>>, String> {
        let call = inner.calls.entry(id.to_string()).or_insert_with(|| Call {
            name: name.to_string(),
            result: watch::channel(None).0,
        });
        if call.name != name {
            return Err(format!("Mismatched Claude tool call {id}"));
        }
        Ok(call.result.subscribe())
    }

    pub fn expect(&self, id: &str, name: &str) -> Result<(), String> {
        Self::expect_locked(&mut self.inner.lock(), id, name).map(|_| ())
    }

    pub fn before(&self, id: &str, name: &str) -> Result<(), String> {
        let mut inner = self.inner.lock();
        Self::expect_locked(&mut inner, id, name)?;
        inner.next = Some(id.to_string());
        Ok(())
    }

    pub async fn call(&self, name: &str) -> Result<Value, String> {
        let (id, mut result) = {
            let mut inner = self.inner.lock();
            let Some(id) = inner.next.take() else {
                return Err("Claude invoked an OpenCode tool without its PreToolUse ID".into());
            };
            let result = Self::expect_locked(&mut inner, &id, name)?;
            (id, result)
        };
        let value = loop {
            if let Some(value) = result.borrow_and_update().clone() {
                break value;
            }
            if result.changed().await.is_err() {
                // The call was dropped without a result (cannot happen: clear() resolves first).
                break ToolResult::cancelled();
            }
        };
        let mut inner = self.inner.lock();
        if let Some(replacement) = value.replacement.clone() {
            inner.replacements.insert(id.clone(), replacement);
        }
        inner.calls.remove(&id);
        Ok(value.mcp)
    }

    pub fn resolve(&self, id: &str, result: ToolResult) -> Result<(), String> {
        let inner = self.inner.lock();
        let Some(call) = inner.calls.get(id) else {
            return Err(format!("No waiting Claude tool call {id}"));
        };
        if call.result.borrow().is_none() {
            call.result.send_replace(Some(result));
        }
        Ok(())
    }

    pub fn after(&self, id: &str) -> Option<Vec<Value>> {
        self.inner.lock().replacements.remove(id)
    }

    /// Call only after interrupt-and-drain; resolving these handlers earlier can start another model call.
    pub fn clear(&self) {
        let mut inner = self.inner.lock();
        for call in inner.calls.values() {
            if call.result.borrow().is_none() {
                call.result.send_replace(Some(ToolResult::cancelled()));
            }
        }
        inner.calls.clear();
        inner.replacements.clear();
        inner.next = None;
    }
}

// ---------------------------------------------------------------------------------------------
// The in-process `opencode` MCP server (`tools/server.ts` over @modelcontextprotocol/server 2.3.1)
// ---------------------------------------------------------------------------------------------

pub struct ToolServer {
    pub(super) tools: Vec<Value>,
    pub(super) definitions: Vec<Value>,
    pub(super) pending: Arc<PendingTools>,
    /// Requests the client cancelled (`notifications/cancelled`): their responses are dropped.
    pub(super) cancelled: Mutex<HashSet<String>>,
}

pub(super) enum McpReply {
    Response(Value),
    /// The request was cancelled: nothing is sent.
    Silent,
}

impl ToolServer {
    pub fn new(tools: Vec<Value>, pending: Arc<PendingTools>) -> Arc<ToolServer> {
        let definitions = convert::definitions(&tools);
        Arc::new(ToolServer {
            tools,
            definitions,
            pending,
            cancelled: Mutex::new(HashSet::new()),
        })
    }

    /// The manifest the SDK captures before `initialize` (`initializeResult` and `toolsListResult`).
    pub fn manifest(&self) -> Value {
        json!({
            "initializeResult": self.initialize_result(MCP_PROTOCOL),
            "toolsListResult": { "tools": self.definitions },
        })
    }

    pub(super) fn initialize_result(&self, version: &str) -> Value {
        json!({ "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": { "name": "opencode", "version": "1.0.0" } })
    }

    pub(super) fn error(id: &Value, code: i64, message: &str) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
    }

    pub(super) async fn request(&self, message: &Value) -> McpReply {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let key = js::stringify(&id);
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result: Result<Value, String> = match method {
            "initialize" => {
                let requested = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let version = if MCP_SUPPORTED.contains(&requested) {
                    requested
                } else {
                    MCP_PROTOCOL
                };
                Ok(self.initialize_result(version))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.definitions })),
            "tools/call" => {
                let name = format!(
                    "{}{}",
                    convert::PREFIX,
                    params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                );
                if convert::original(&name, &self.tools).is_none() {
                    Err(format!(
                        "Claude Code called an unregistered OpenCode tool: {name}"
                    ))
                } else {
                    self.pending.call(&name).await
                }
            }
            _ => return McpReply::Response(Self::error(&id, -32601, "Method not found")),
        };
        if self.cancelled.lock().remove(&key) {
            return McpReply::Silent;
        }
        McpReply::Response(match result {
            Ok(result) => json!({ "result": result, "jsonrpc": "2.0", "id": id }),
            Err(message) => Self::error(&id, -32603, &message),
        })
    }

    pub(super) fn notification(&self, message: &Value) {
        if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
            && let Some(id) = message.get("params").and_then(|p| p.get("requestId"))
        {
            self.cancelled.lock().insert(js::stringify(id));
        }
    }
}

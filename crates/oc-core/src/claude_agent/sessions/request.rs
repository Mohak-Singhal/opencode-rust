//! A request to run one turn, its launch fingerprint and the saved-record keys it addresses.

use super::super::js;
use super::super::process::SystemPrompt;
use super::ports::EmitFn;
use super::records_key;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;

/// `ClaudeSessions.Request`.
#[derive(Clone)]
pub struct Request {
    /// Only primary calls have one. Side calls run in a throwaway process.
    pub session_id: Option<String>,
    /// Native OpenCode fork lineage, or the session supplying a compaction/generate snapshot.
    pub source_id: Option<String>,
    pub model: String,
    pub effort: Option<String>,
    pub max_output_tokens: Option<f64>,
    pub connection: Vec<(String, String)>,
    pub system: SystemPrompt,
    pub prompt: Vec<Value>,
    pub tools: Vec<Value>,
    pub native_tools: Vec<String>,
    pub max_turns: Option<u8>,
    pub thinking_disabled: bool,
    pub emit: Arc<Mutex<Box<EmitFn>>>,
}

impl Request {
    /// The settings that need a new process to change.
    pub(super) fn launch(&self) -> String {
        let system = match &self.system {
            SystemPrompt::Default => Value::Null,
            SystemPrompt::Text(text) => json!(text),
            SystemPrompt::Preset { append } => {
                json!({ "type": "preset", "preset": "claude_code", "snapshot": false, "append": append })
            }
        };
        let connection: serde_json::Map<String, Value> = self
            .connection
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        js::stringify(&json!([
            self.max_output_tokens.map(oc_ai::json::num),
            connection,
            system,
            self.tools,
            self.native_tools,
            self.max_turns,
            self.thinking_disabled
        ]))
    }
}

pub(super) fn config_dir(request: &Request) -> Option<&str> {
    request
        .connection
        .iter()
        .find(|(key, _)| key == "CLAUDE_CONFIG_DIR")
        .map(|(_, value)| value.as_str())
}

pub(super) fn record_key(session_id: &str, config_dir: Option<&str>) -> String {
    match config_dir {
        Some(dir) => format!("{}:{dir}", records_key(session_id)),
        None => records_key(session_id),
    }
}

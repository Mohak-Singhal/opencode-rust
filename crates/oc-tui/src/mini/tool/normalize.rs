//! Normalization of tool inputs, files, and metadata across persisted shapes and aliases.

use crate::mini::types::{ToolPart, ToolStatus};
use crate::mini::util::{canonical_tool_name, dict, finite_number, text};
use serde_json::{Map, Value};

pub(super) fn normalize_input(name: &str, value: &Value) -> Map<String, Value> {
    let mut input = dict(Some(value));
    let path = match input.get("path") {
        Some(Value::String(s)) => s.clone(),
        _ => text(input.get("filePath")),
    };
    let agent = match input.get("agent") {
        Some(Value::String(s)) => s.clone(),
        _ => text(input.get("subagent_type")),
    };
    if ["read", "write", "edit", "lsp"].contains(&name) && !path.is_empty() {
        input.insert("path".into(), Value::String(path));
    }
    if name == "subagent" && !agent.is_empty() {
        input.insert("agent".into(), Value::String(agent));
    }
    input
}

fn normalize_file(value: &Value) -> Option<Map<String, Value>> {
    let file = dict(Some(value));
    let name = [
        text(file.get("file")),
        text(file.get("relativePath")),
        text(file.get("filePath")),
    ]
    .into_iter()
    .find(|s| !s.is_empty())?;
    let legacy = text(file.get("type"));
    let status = {
        let s = text(file.get("status"));
        if !s.is_empty() {
            s
        } else {
            match legacy.as_str() {
                "add" => "added".into(),
                "delete" => "deleted".into(),
                "update" => "modified".into(),
                "move" => "moved".into(),
                _ => legacy.clone(),
            }
        }
    };
    let patch = file
        .get("patch")
        .and_then(|p| p.as_str())
        .map(|s| s.to_string());
    let deletions = finite_number(file.get("deletions"));
    let mut out = file.clone();
    out.insert("file".into(), Value::String(name));
    if status == "moved" && !text(file.get("filePath")).is_empty() {
        out.insert("from".into(), Value::String(text(file.get("filePath"))));
    }
    if !status.is_empty() {
        out.insert("status".into(), Value::String(status));
    }
    if let Some(p) = patch {
        out.insert("patch".into(), Value::String(p));
    }
    if let Some(d) = deletions {
        out.insert("deletions".into(), serde_json::json!(d));
    }
    Some(out)
}

pub(super) fn normalize_metadata(name: &str, value: &Value) -> Map<String, Value> {
    let mut metadata = dict(Some(value));
    let files: Vec<Value> = metadata
        .get("files")
        .and_then(|f| f.as_array())
        .map(|a| {
            a.iter()
                .filter_map(normalize_file)
                .map(Value::Object)
                .collect()
        })
        .unwrap_or_default();
    let session_id = {
        let s = text(metadata.get("sessionID"));
        if s.is_empty() {
            text(metadata.get("sessionId"))
        } else {
            s
        }
    };
    if ["edit", "patch"].contains(&name) && metadata.get("files").is_some_and(|f| f.is_array()) {
        metadata.insert("files".into(), Value::Array(files));
    }
    if name == "subagent" && !session_id.is_empty() {
        metadata.insert("sessionID".into(), Value::String(session_id));
    }
    metadata
}

/// `toolDisplayMetadata(state)`.
fn tool_display_metadata(part: &ToolPart) -> Value {
    if part.status == ToolStatus::Streaming {
        return Value::Object(Map::new());
    }
    match &part.metadata {
        Value::Object(m) => Value::Object(m.clone()),
        _ => Value::Object(Map::new()),
    }
}

/// `toolDisplayContent(state)`.
pub fn tool_display_content(part: &ToolPart) -> &[Value] {
    match part.status {
        ToolStatus::Streaming | ToolStatus::Running => &[],
        _ => &part.content,
    }
}

/// `normalizeTool(tool)`.
pub fn normalize_tool(tool: &ToolPart) -> ToolPart {
    let name = canonical_tool_name(&tool.name).to_string();
    if tool.status == ToolStatus::Streaming {
        return ToolPart {
            name,
            ..tool.clone()
        };
    }
    ToolPart {
        input: Value::Object(normalize_input(&name, &tool.input)),
        metadata: Value::Object(normalize_metadata(&name, &tool_display_metadata(tool))),
        name,
        ..tool.clone()
    }
}

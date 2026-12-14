//! Migrating legacy tool calls, errors, finish reasons, and file parts, plus synthetic ids.

use std::collections::HashSet;

use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::MessageRow;
use crate::v1_import::js::{decode_uri_component, node_base64_decode};
use crate::v1_import::transform::{get_obj, get_str};

pub(super) const RENAMED_TOOLS: [(&str, &str); 3] = [
    ("bash", "shell"),
    ("task", "subagent"),
    ("apply_patch", "patch"),
];

pub(super) const PATH_TOOLS: [&str; 3] = ["read", "edit", "write"];

pub(super) const REMOVED_TOOLS: [&str; 1] = ["todowrite"];

/// `legacyToolNotice`: tells the model about V1 tools in the still-visible history whose V2 names or arguments
/// differ.
pub(super) fn legacy_tool_notice(messages: &[MessageRow]) -> Option<String> {
    let start = messages
        .iter()
        .rposition(|m| m.r#type == "compaction")
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut called: HashSet<&str> = HashSet::new();
    for m in &messages[start..] {
        if m.r#type != "assistant" {
            continue;
        }
        for item in m
            .data
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if item.get("type").and_then(Value::as_str) == Some("tool")
                && let Some(name) = item.get("name").and_then(Value::as_str)
            {
                called.insert(name);
            }
        }
    }
    let list = |names: &[&str]| {
        names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let renamed: Vec<(&str, &str)> = RENAMED_TOOLS
        .iter()
        .copied()
        .filter(|(n, _)| called.contains(n))
        .collect();
    let paths: Vec<&str> = PATH_TOOLS
        .iter()
        .copied()
        .filter(|n| called.contains(n))
        .collect();
    let removed: Vec<&str> = REMOVED_TOOLS
        .iter()
        .copied()
        .filter(|n| called.contains(n))
        .collect();
    let mut parts: Vec<String> = Vec::new();
    if renamed.len() == 1 {
        parts.push(format!(
            "The `{}` tool is now `{}` and must be called by that name.",
            renamed[0].0, renamed[0].1
        ));
    } else if renamed.len() > 1 {
        parts.push(format!(
            "The following tools were renamed and must be called by their new names: {}.",
            renamed
                .iter()
                .map(|(o, n)| format!("`{o}` is now `{n}`"))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    if called.contains("task") {
        parts.push("The `subagent` tool takes `agent` instead of `subagent_type` and `sessionID` instead of `task_id`.".into());
    }
    if paths.len() == 1 {
        parts.push(format!(
            "The `{}` tool now takes `path` instead of `filePath`.",
            paths[0]
        ));
    } else if paths.len() > 1 {
        parts.push(format!(
            "The following tools now take `path` instead of `filePath`: {}.",
            list(&paths)
        ));
    }
    if called.contains("skill") {
        parts.push("The `skill` tool now takes `id` instead of `name`.".into());
    }
    if removed.len() == 1 {
        parts.push(format!("The `{}` tool is no longer available by default. Only call it if it is in your tool list.", removed[0]));
    } else if removed.len() > 1 {
        parts.push(format!(
            "The following tools are no longer available by default. Only call them if they are in your tool list: {}.",
            list(&removed)
        ));
    }
    if parts.is_empty() {
        return None;
    }
    let mut all = vec!["The available tools have changed.".to_string()];
    all.extend(parts);
    Some(all.join("\n\n"))
}

pub(super) fn migrate_tool(part: &Map<String, Value>, fallback: i64) -> Value {
    let mut out = Map::new();
    out.insert("type".into(), "tool".into());
    out.insert(
        "id".into(),
        part.get("callID").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "name".into(),
        part.get("tool").cloned().unwrap_or(Value::Null),
    );
    if let Some(m) = part.get("metadata") {
        out.insert("native".into(), m.clone());
    }
    let empty = Map::new();
    let state = get_obj(part, "state").unwrap_or(&empty);
    let status = get_str(state, "status").unwrap_or("");
    let input = state.get("input").cloned().unwrap_or(Value::Null);
    let time = get_obj(state, "time");
    let t = |k: &str| time.and_then(|t| t.get(k)).cloned().unwrap_or(Value::Null);
    let mut s = Map::new();
    match status {
        "completed" => {
            s.insert("status".into(), "completed".into());
            s.insert("input".into(), input);
            let compacted = time.is_some_and(|t| t.contains_key("compacted"));
            let content: Vec<Value> = if !compacted {
                let mut c = vec![
                    json!({"type": "text", "text": state.get("output").cloned().unwrap_or(Value::Null)}),
                ];
                for file in state
                    .get("attachments")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(file) = file.as_object() else {
                        continue;
                    };
                    let mut f = Map::new();
                    f.insert("type".into(), "file".into());
                    f.insert(
                        "uri".into(),
                        file.get("url").cloned().unwrap_or(Value::Null),
                    );
                    f.insert(
                        "mime".into(),
                        file.get("mime").cloned().unwrap_or(Value::Null),
                    );
                    if let Some(name) = get_str(file, "filename").filter(|n| !n.is_empty()) {
                        f.insert("name".into(), name.into());
                    }
                    c.push(Value::Object(f));
                }
                c
            } else {
                vec![json!({"type": "text", "text": "[Old tool result content cleared]"})]
            };
            s.insert("content".into(), Value::Array(content));
            s.insert(
                "metadata".into(),
                state.get("metadata").cloned().unwrap_or(Value::Null),
            );
            out.insert("state".into(), Value::Object(s));
            out.insert(
                "time".into(),
                json!({"created": t("start"), "completed": t("end")}),
            );
        }
        "error" => {
            s.insert("status".into(), "error".into());
            s.insert("input".into(), input);
            s.insert(
                "error".into(),
                json!({"type": "tool.execution", "message": state.get("error").cloned().unwrap_or(Value::Null)}),
            );
            let metadata = get_obj(state, "metadata");
            if let Some(output) = metadata
                .and_then(|m| m.get("output"))
                .filter(|o| o.is_string())
            {
                s.insert("content".into(), json!([{"type": "text", "text": output}]));
            }
            if let Some(m) = state.get("metadata") {
                s.insert("metadata".into(), m.clone());
            }
            out.insert("state".into(), Value::Object(s));
            out.insert(
                "time".into(),
                json!({"created": t("start"), "completed": t("end")}),
            );
        }
        _ => {
            s.insert("status".into(), "error".into());
            s.insert("input".into(), input);
            s.insert(
                "error".into(),
                json!({"type": "tool.interrupted", "message": "Tool execution was interrupted before V2 migration"}),
            );
            let running = status == "running";
            if running && let Some(m) = state.get("metadata") {
                s.insert("metadata".into(), m.clone());
            }
            out.insert("state".into(), Value::Object(s));
            let created = if running {
                t("start")
            } else {
                Value::from(fallback)
            };
            out.insert("time".into(), json!({"created": created}));
        }
    }
    Value::Object(out)
}

pub(super) fn migrate_error(error: &Map<String, Value>) -> Value {
    let name = get_str(error, "name").unwrap_or("");
    let data = get_obj(error, "data");
    let message = match data.and_then(|d| d.get("message")) {
        Some(m) if data.is_some_and(|d| d.contains_key("message")) => m.clone(),
        _ if name == "MessageOutputLengthError" => "The model exceeded its output limit".into(),
        _ => name.into(),
    };
    let ty = match name {
        "ProviderAuthError" => "provider.auth",
        "ContentFilterError" => "provider.content-filter",
        "ContextOverflowError" => "provider.invalid-request",
        "StructuredOutputError" | "MessageOutputLengthError" => "provider.invalid-output",
        "MessageAbortedError" => "aborted",
        "APIError" => "provider.error",
        _ => "unknown",
    };
    json!({"type": ty, "message": message})
}

pub(super) fn normalize_finish(finish: Option<&str>) -> Option<&'static str> {
    let finish = finish.filter(|f| !f.is_empty())?;
    Some(
        [
            "stop",
            "length",
            "tool-calls",
            "content-filter",
            "error",
            "unknown",
        ]
        .into_iter()
        .find(|v| *v == finish)
        .unwrap_or("unknown"),
    )
}

pub(super) fn migrate_file(part: &Map<String, Value>) -> Result<Vec<Value>, String> {
    let url = get_str(part, "url").unwrap_or("");
    if !url.starts_with("data:") {
        return Ok(vec![]);
    }
    let Some(comma) = url.find(',') else {
        return Ok(vec![]);
    };
    let header = &url[..comma];
    let payload = &url[comma + 1..];
    let bytes = if header.ends_with(";base64") {
        node_base64_decode(payload)
    } else {
        decode_uri_component(payload)?.into_bytes()
    };
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let source = get_obj(part, "source");
    let mut out = Map::new();
    out.insert("data".into(), data.into());
    out.insert(
        "mime".into(),
        part.get("mime").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "source".into(),
        match source {
            Some(s) if get_str(s, "type") == Some("resource") => {
                json!({"type": "uri", "uri": s.get("uri").cloned().unwrap_or(Value::Null)})
            }
            _ => json!({"type": "inline"}),
        },
    );
    if let Some(name) = get_str(part, "filename").filter(|n| !n.is_empty()) {
        out.insert("name".into(), name.into());
    }
    if let Some(source) = source {
        let text = get_obj(source, "text");
        let f = |k: &str| text.and_then(|t| t.get(k)).cloned().unwrap_or(Value::Null);
        out.insert(
            "mention".into(),
            json!({"text": f("value"), "start": f("start"), "end": f("end")}),
        );
    }
    Ok(vec![Value::Object(out)])
}

pub(super) fn unavailable_file(part: &Map<String, Value>) -> String {
    let source = get_obj(part, "source");
    let label = match get_str(part, "filename") {
        Some(f) => f.to_string(),
        None => match source {
            Some(s) if get_str(s, "type") == Some("resource") => {
                get_str(s, "uri").unwrap_or("").to_string()
            }
            _ => get_str(part, "url").unwrap_or("").to_string(),
        },
    };
    format!(
        "[Attachment unavailable after migration: {label} ({})]",
        get_str(part, "mime").unwrap_or("")
    )
}

/// `syntheticID`: the first 16 characters of `source` plus 14 base62 digits of
/// `sha256("v1-synthetic:<source>[:<salt>]")`, salted until unused.
pub fn synthetic_id(source: &str, used: &mut HashSet<String>) -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let prefix: String = {
        let units: Vec<u16> = source.encode_utf16().take(16).collect();
        String::from_utf16_lossy(&units)
    };
    let mut salt = 0u64;
    loop {
        let input = if salt == 0 {
            format!("v1-synthetic:{source}")
        } else {
            format!("v1-synthetic:{source}:{salt}")
        };
        let mut value: Vec<u8> = Sha256::digest(input.as_bytes()).to_vec();
        let mut suffix = Vec::with_capacity(14);
        for _ in 0..14 {
            // value /= 62, remainder → digit (big-endian long division).
            let mut rem: u32 = 0;
            for byte in value.iter_mut() {
                let cur = (rem << 8) | *byte as u32;
                *byte = (cur / 62) as u8;
                rem = cur % 62;
            }
            suffix.push(ALPHABET[rem as usize]);
        }
        suffix.reverse();
        let id = format!(
            "{prefix}{}",
            String::from_utf8(suffix).expect("base62 alphabet is ASCII")
        );
        if used.insert(id.clone()) {
            return id;
        }
        salt += 1;
    }
}

//! Converting stored messages and parts to their wire form and estimating their size.

use oc_schema::types::ModelRef;
use serde_json::{Value, json};

use super::{RowMsg, estimate_media, safe_json, same_model, str_at, to_model_ref};
use crate::context_usage::RawRole;
use crate::context_usage::classify::{estimate_tokens, js_len};
use crate::context_usage::wire::attachments::{
    stubbed, user_attachment_content, wire_msg, wire_text,
};

pub(super) fn variant_effort(variant: Option<&str>) -> Option<Option<String>> {
    match variant {
        None | Some("default") => Some(None),
        Some(v) if oc_ai::types::REASONING_EFFORTS.contains(&v) => Some(Some(v.to_string())),
        _ => None,
    }
}

pub(super) fn tool_wire_input(part: &Value) -> Value {
    let state = part.get("state");
    let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
    let input = state
        .and_then(|s| s.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    if status == Some("streaming")
        && let Some(s) = input.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        return parsed;
    }
    input
}

/// `toolResult` wire shape for a settled tool part; `None` while streaming/running.
pub(super) fn tool_result_wire(part: &Value) -> Option<Value> {
    let state = part.get("state")?;
    let status = state.get("status")?.as_str()?;
    let id = str_at(part, "id");
    let name = str_at(part, "name");
    match status {
        "completed" => {
            let content = state
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let result = if content.len() == 1 {
                let only = &content[0];
                if only.get("type").and_then(Value::as_str) == Some("text") {
                    json!({"type": "text", "value": str_at(only, "text")})
                } else {
                    json!({"type": "content", "value": content})
                }
            } else {
                json!({"type": "content", "value": content})
            };
            Some(json!({"type": "tool-result", "id": id, "name": name, "result": result}))
        }
        "error" => {
            let result = json!({
                "error": state.get("error").cloned().unwrap_or(Value::Null),
                "content": state.get("content").cloned().unwrap_or(json!([])),
            });
            Some(
                json!({"type": "tool-result", "id": id, "name": name, "result": result, "resultType": "error"}),
            )
        }
        _ => None,
    }
}

pub(super) fn ran_tool(part: &Value) -> bool {
    part.get("time")
        .and_then(|t| t.get("ran"))
        .is_some_and(|v| !v.is_null())
        || part
            .get("state")
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            == Some("completed")
}

/// `assistant()` from to-llm-message.ts, on the stored JSON shape.
pub(super) fn assistant_wire(data: &Value, model: &ModelRef) -> Vec<Value> {
    let msg_model = data.get("model").and_then(to_model_ref);
    let same_provider = msg_model
        .as_ref()
        .is_some_and(|m| m.provider_id == model.provider_id);
    let same_model = msg_model.as_ref().is_some_and(|m| same_model(m, model));
    let _ = same_provider;
    let content: Vec<Value> = data
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let error = data.get("error").filter(|v| !v.is_null());
    let aborted = error.is_some_and(|e| e.get("type").and_then(Value::as_str) == Some("aborted"));
    let kept: &[Value] = if error.is_none() || aborted {
        &content
    } else {
        let last = content.iter().rposition(|item| {
            item.get("type").and_then(Value::as_str) == Some("tool")
                && item.get("executed").and_then(Value::as_bool) != Some(true)
                && ran_tool(item)
        });
        &content[..last.map_or(0, |i| i + 1)]
    };
    let cut = error.is_some() || data.get("finish").is_none_or(Value::is_null);
    let items: Vec<(usize, &Value)> = kept
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !cut || item.get("type").and_then(Value::as_str) != Some("tool")
                || ran_tool(item)
                || item
                    .get("state")
                    .and_then(|s| s.get("error"))
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.starts_with("tool.input"))
        })
        .collect();
    let mut meaningful: Vec<Value> = Vec::new();
    for (position, (_index, item)) in items.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                meaningful.push(json!({"type": "text", "text": str_at(item, "text")}));
            }
            Some("reasoning") => {
                if cut
                    && !items[position + 1..].iter().any(|(_, after)| {
                        after.get("type").and_then(Value::as_str) == Some("tool")
                            || (after.get("type").and_then(Value::as_str) == Some("text")
                                && !str_at(after, "text").trim().is_empty())
                    })
                {
                    continue;
                }
                let text = str_at(item, "text");
                if same_model {
                    let mut part = json!({"type": "reasoning", "text": text});
                    if let Some(native) = item.get("native").filter(|v| !v.is_null()) {
                        part["native"] = native.clone();
                    }
                    meaningful.push(part);
                } else if !text.is_empty() {
                    meaningful.push(json!({"type": "reasoning", "text": text}));
                }
            }
            Some("tool") => {
                meaningful.push(json!({
                    "type": "tool-call",
                    "id": str_at(item, "id"),
                    "name": str_at(item, "name"),
                    "input": tool_wire_input(item),
                }));
                if item.get("executed").and_then(Value::as_bool) == Some(true)
                    && let Some(result) = tool_result_wire(item)
                {
                    meaningful.push(result);
                }
            }
            _ => {}
        }
    }
    let meaningful: Vec<Value> = meaningful
        .into_iter()
        .filter(|p| match p.get("type").and_then(Value::as_str) {
            Some("text") => {
                let t = str_at(p, "text");
                if cut {
                    !t.trim().is_empty()
                } else {
                    !t.is_empty()
                }
            }
            Some("reasoning") => !str_at(p, "text").is_empty() || p.get("native").is_some(),
            _ => true,
        })
        .collect();
    let results: Vec<Value> = items
        .iter()
        .filter_map(|(_, item)| {
            if item.get("type").and_then(Value::as_str) != Some("tool") {
                return None;
            }
            if item.get("executed").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            tool_result_wire(item).map(|r| wire_msg("tool", vec![r]))
        })
        .collect();
    if meaningful.is_empty() {
        return results;
    }
    let mut out = vec![wire_msg("assistant", meaningful)];
    out.extend(results);
    out
}

/// Compaction wire messages, via the typed message and the shared lowering.
pub(super) fn compaction_wire(msg: &RowMsg, model: &ModelRef) -> Vec<Value> {
    let Ok(typed) = oc_schema::Message::from_row(&msg.id, &msg.kind, &msg.data.to_string()) else {
        return Vec::new();
    };
    crate::lower::to_llm_message(&typed, model, &model.provider_id)
        .iter()
        .map(typed_part_to_wire)
        .collect()
}

pub(super) fn typed_part_to_wire(m: &oc_ai::types::Message) -> Value {
    let content: Vec<Value> = m.content.iter().map(typed_content_to_wire).collect();
    json!({"role": m.role.as_str(), "content": content})
}

pub(super) fn typed_content_to_wire(p: &oc_ai::types::ContentPart) -> Value {
    use oc_ai::media::MediaSource;
    use oc_ai::types::{ContentPart, ToolResultValue};
    match p {
        ContentPart::Text(t) => json!({"type": "text", "text": t.text}),
        ContentPart::Reasoning(r) => json!({"type": "reasoning", "text": r.text}),
        ContentPart::Compaction(c) => {
            let mut v = json!({"type": "compaction"});
            if let Some(text) = &c.text {
                v["text"] = json!(text);
            }
            v
        }
        ContentPart::Effort(_) => json!({"type": "effort"}),
        ContentPart::Media(m) => {
            let (data, media_type): (String, String) = match &m.media.source {
                MediaSource::Base64 { data, media_type } => (data.clone(), media_type.clone()),
                MediaSource::Bytes { data, media_type } => {
                    use base64::Engine;
                    (
                        base64::engine::general_purpose::STANDARD.encode(data),
                        media_type.clone(),
                    )
                }
                MediaSource::Url {
                    url, media_type, ..
                } => (url.clone(), media_type.clone().unwrap_or_default()),
                MediaSource::Ref { id, media_type, .. } => {
                    (id.clone(), media_type.clone().unwrap_or_default())
                }
            };
            let mut v = json!({
                "type": "media",
                "media": {"type": "base64", "data": data, "mediaType": media_type},
            });
            if let Some(filename) = &m.filename {
                v["filename"] = json!(filename);
            }
            v
        }
        ContentPart::ToolCall(c) => {
            json!({"type": "tool-call", "id": c.id, "name": c.name, "input": c.input})
        }
        ContentPart::ToolResult(r) => {
            let result = match &r.result {
                ToolResultValue::Content(items) => json!({"type": "content", "value": items}),
                ToolResultValue::Text(v) => json!({"type": "text", "value": v}),
                ToolResultValue::Json(v) => json!({"type": "json", "value": v}),
                ToolResultValue::Error(v) => json!({"error": v}),
            };
            json!({"type": "tool-result", "id": r.id, "name": r.name, "result": result})
        }
    }
}

/// `toLLMMessages([stubMsg(m)], model)` for one stored message.
pub(super) fn wire_messages(msg: &RowMsg, model: &ModelRef) -> Vec<Value> {
    let data = stubbed(msg);
    match msg.kind.as_str() {
        "agent-switched" | "idle" => Vec::new(),
        "model-switched" => {
            let Some(previous) = data.get("previous").filter(|v| !v.is_null()) else {
                return Vec::new();
            };
            let (Some(to), Some(from)) = (
                data.get("model").and_then(to_model_ref),
                to_model_ref(previous),
            ) else {
                return Vec::new();
            };
            if !same_model(&to, model) || !same_model(&from, model) {
                return Vec::new();
            }
            match (
                variant_effort(to.variant.as_deref()),
                variant_effort(from.variant.as_deref()),
            ) {
                (Some(_), Some(_)) => vec![wire_msg("system", vec![json!({"type": "effort"})])],
                _ => Vec::new(),
            }
        }
        "location-switched" => {
            let directory = data
                .get("location")
                .and_then(|l| l.get("directory"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![wire_msg(
                "user",
                vec![wire_text(&format!(
                    "The working directory has been changed to {directory}."
                ))],
            )]
        }
        "user" => {
            let mut content: Vec<Value> = Vec::new();
            if let Some(skills) = data.get("skills").and_then(Value::as_array) {
                for skill in skills {
                    if let Some(text) = skill
                        .get("text")
                        .filter(|v| !v.is_null())
                        .and_then(Value::as_str)
                    {
                        content.push(wire_text(text));
                    }
                }
            }
            let text = str_at(&data, "text");
            if !text.is_empty() {
                content.push(wire_text(&text));
            }
            if let Some(files) = data.get("files").and_then(Value::as_array) {
                content.extend(user_attachment_content(files));
            }
            if content.is_empty() {
                Vec::new()
            } else {
                vec![wire_msg("user", content)]
            }
        }
        "synthetic" | "skill" => vec![wire_msg("user", vec![wire_text(&str_at(&data, "text"))])],
        "system" => vec![wire_msg("system", vec![wire_text(&str_at(&data, "text"))])],
        "shell" => {
            if msg
                .metadata()
                .and_then(|m| m.get("background"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Vec::new();
            }
            let output = data
                .get("output")
                .and_then(|o| o.get("output"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![wire_msg(
                "user",
                vec![wire_text(&format!(
                    "The following shell command was executed by the user:\n\nCommand:\n{}\n\nOutput:\n{}",
                    str_at(&data, "command"),
                    output
                ))],
            )]
        }
        "assistant" => assistant_wire(&data, model),
        "compaction" => {
            if str_at(&data, "status") != "completed" {
                Vec::new()
            } else {
                compaction_wire(msg, model)
            }
        }
        _ => Vec::new(),
    }
}

/// `partChars` (context-usage.ts).
pub(super) fn part_chars(p: &Value) -> i64 {
    let kind = p.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" | "reasoning" => js_len(&str_at(p, "text")) as i64,
        "compaction" => p
            .get("text")
            .and_then(Value::as_str)
            .map(|t| js_len(t) as i64)
            .unwrap_or(0),
        "tool-call" => {
            js_len(&str_at(p, "name")) as i64
                + safe_json(p.get("input").unwrap_or(&Value::Null)).len() as i64
        }
        "tool-result" => {
            let result = p.get("result").cloned().unwrap_or(Value::Null);
            if result.get("type").and_then(Value::as_str) == Some("content") {
                result
                    .get("value")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                            .map(|c| js_len(&str_at(c, "text")) as i64)
                            .sum()
                    })
                    .unwrap_or(0)
            } else {
                match result.get("value") {
                    Some(Value::String(s)) => js_len(s) as i64,
                    Some(v) => safe_json(v).len() as i64,
                    None => 0,
                }
            }
        }
        _ => 0,
    }
}

/// `estimatePart` (session/compaction.ts) over a wire part in JSON shape.
pub(super) fn estimate_part_wire(p: &Value) -> i64 {
    let kind = p.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "compaction" => {
            let text = p.get("text").and_then(Value::as_str).unwrap_or_default();
            estimate_tokens(js_len(text) as i64, 4.0)
        }
        "effort" => 0,
        "text" | "reasoning" => estimate_tokens(js_len(&str_at(p, "text")) as i64, 4.0),
        "media" => {
            let media = p.get("media");
            let mime = media
                .and_then(|m| m.get("mediaType"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let len = media
                .and_then(|m| m.get("data"))
                .and_then(Value::as_str)
                .map(|d| js_len(d) as i64)
                .unwrap_or(0);
            estimate_media(mime, len)
        }
        "tool-call" => estimate_tokens(part_chars(p), 4.0),
        "tool-result" => {
            let result = p.get("result").cloned().unwrap_or(Value::Null);
            if result.get("type").and_then(Value::as_str) == Some("content") {
                result
                    .get("value")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|c| {
                                if c.get("type").and_then(Value::as_str) == Some("text") {
                                    estimate_tokens(js_len(&str_at(c, "text")) as i64, 4.0)
                                } else {
                                    estimate_media(
                                        &str_at(c, "mime"),
                                        js_len(&str_at(c, "uri")) as i64,
                                    )
                                }
                            })
                            .sum()
                    })
                    .unwrap_or(0)
            } else {
                match result.get("value") {
                    Some(Value::String(s)) => estimate_tokens(js_len(s) as i64, 4.0),
                    Some(v) => estimate_tokens(safe_json(v).len() as i64, 4.0),
                    None => 0,
                }
            }
        }
        _ => 0,
    }
}

pub(super) fn to_role(role: &str) -> RawRole {
    match role {
        "system" => RawRole::System,
        "assistant" => RawRole::Assistant,
        "tool" => RawRole::Tool,
        _ => RawRole::User,
    }
}

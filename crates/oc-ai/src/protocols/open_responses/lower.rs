//! Lowering of messages and their content (text, media, hosted-tool items) into Responses input items.

use super::{Adapter, DEFAULT_EFFORT, metadata_key};
use crate::compile::effort_update;
use crate::error::AIError;
use crate::json::{Object, encode};
use crate::media::MediaKind;
use crate::protocols::openai_freeform as freeform;
use crate::protocols::shared;
use crate::protocols::shared::{tool_file_media, tool_result_text, unsupported_content};
use crate::types::{
    ContentPart, LLMRequest, MediaPart, ProviderMetadata, Role, TextPart, ToolChanges, ToolContent,
    ToolResultValue,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

fn item_id(pm: Option<&ProviderMetadata>, key: &str) -> Option<String> {
    let id = pm?.get(key)?.as_object()?.get("itemId")?.as_str()?;
    let sep = id.find('_')?;
    if sep > 0 && sep < id.len() - 1 {
        Some(id.to_string())
    } else {
        None
    }
}

pub(super) fn message_phase(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Null) => Some(Value::Null),
        Some(Value::String(s)) if s == "commentary" || s == "final_answer" => {
            Some(Value::String(s.clone()))
        }
        _ => None,
    }
}

fn lower_media(
    part: &MediaPart,
    request: &LLMRequest,
    adapter: &Adapter,
) -> Result<Value, AIError> {
    if let Some(lowered) = adapter.lower_media.and_then(|hook| hook(part)) {
        return Ok(lowered);
    }
    let key = metadata_key(request);
    let detail = match part
        .provider_metadata
        .as_ref()
        .and_then(|pm| pm.get(&key))
        .and_then(|m| m.get("detail"))
    {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(AIError::invalid_request("Invalid image detail")),
    };
    let mime = part.media.media_type().to_lowercase();
    let url = part.media.url_value().map(String::from);
    let location = match &url {
        Some(u) => u.clone(),
        None => shared::require_inline_media(adapter.name, &part.media)?.data_url,
    };
    if part.media.kind() != MediaKind::Image {
        if part.media.kind() == MediaKind::Video {
            return Ok(json!({"type": "input_video", "video_url": location}));
        }
        let mut o = Object::new();
        o.insert("type".into(), json!("input_file"));
        if let Some(u) = url {
            o.insert("file_url".into(), json!(u));
            if let Some(d) = detail {
                o.insert("detail".into(), json!(d));
            }
            return Ok(Value::Object(o));
        }
        o.insert(
            "filename".into(),
            json!(
                part.filename
                    .clone()
                    .unwrap_or_else(|| if mime == "application/pdf" {
                        "document.pdf".into()
                    } else {
                        "file".into()
                    })
            ),
        );
        if let Some(d) = detail {
            o.insert("detail".into(), json!(d));
        }
        o.insert("file_data".into(), json!(location));
        return Ok(Value::Object(o));
    }
    let mut o = Object::new();
    o.insert("type".into(), json!("input_image"));
    o.insert("image_url".into(), json!(location));
    if let Some(d) = detail {
        o.insert("detail".into(), json!(d));
    }
    Ok(Value::Object(o))
}

fn lower_content_item(
    item: &ToolContent,
    request: &LLMRequest,
    adapter: &Adapter,
) -> Result<Value, AIError> {
    match item {
        ToolContent::Text { text } => Ok(json!({"type": "input_text", "text": text})),
        ToolContent::File { uri, mime, name } => lower_media(
            &tool_file_media(uri, mime, name.as_deref()),
            request,
            adapter,
        ),
    }
}

/// Built-in hosted item validation (`HostedToolItem` union).
fn is_builtin_hosted(value: &Value) -> bool {
    let Some(o) = value.as_object() else {
        return false;
    };
    let id_ok = o.get("id").map(Value::is_string).unwrap_or(false);
    let opt_str = |k: &str| o.get(k).map(Value::is_string).unwrap_or(true);
    let opt_null_obj = |k: &str| {
        o.get(k)
            .map(|v| v.is_object() || v.is_null())
            .unwrap_or(true)
    };
    if !id_ok || !opt_str("status") {
        return false;
    }
    match o.get("type").and_then(Value::as_str) {
        Some("web_search_call") => opt_null_obj("action"),
        Some("file_search_call") => {
            o.get("queries")
                .map(|q| {
                    q.as_array()
                        .map(|a| a.iter().all(Value::is_string))
                        .unwrap_or(false)
                })
                .unwrap_or(true)
                && o.get("results")
                    .map(|r| {
                        r.is_null()
                            || r.as_array()
                                .map(|a| a.iter().all(Value::is_object))
                                .unwrap_or(false)
                    })
                    .unwrap_or(true)
        }
        Some("code_interpreter_call") => {
            o.get("code")
                .map(|v| v.is_string() || v.is_null())
                .unwrap_or(true)
                && o.get("container_id")
                    .map(|v| v.is_string() || v.is_null())
                    .unwrap_or(true)
                && o.get("outputs")
                    .map(|r| {
                        r.is_null()
                            || r.as_array()
                                .map(|a| a.iter().all(Value::is_object))
                                .unwrap_or(false)
                    })
                    .unwrap_or(true)
        }
        Some("mcp_call") => {
            opt_str("server_label")
                && opt_str("name")
                && opt_str("arguments")
                && o.get("output")
                    .map(|v| v.is_string() || v.is_null())
                    .unwrap_or(true)
        }
        _ => false,
    }
}

/// Tool-change observer threaded through lowering.
pub type ToolChangesFn<'a> = dyn FnMut(&ToolChanges) -> Result<Vec<Value>, AIError> + 'a;

pub(super) fn lower_messages(
    request: &LLMRequest,
    adapter: &Adapter,
    mut changes: Option<&mut ToolChangesFn<'_>>,
) -> Result<Vec<Value>, AIError> {
    let mut input: Vec<Value> = vec![];
    let key = metadata_key(request);
    let custom = freeform::tools(request);
    // A call replays as the type its tool is declared with now.
    let custom_tool = |name: &str, namespace: &Option<String>| {
        if namespace.is_none() {
            custom.get(name)
        } else {
            None
        }
    };
    for message in &request.messages {
        let metadata = match message
            .provider_metadata
            .as_ref()
            .and_then(|pm| pm.get(&key))
        {
            None => None,
            Some(Value::Object(o)) => {
                let valid = o.get("itemId").map(Value::is_string).unwrap_or(true)
                    && o.get("status").map(Value::is_string).unwrap_or(true)
                    && o.get("phase")
                        .map(|p| message_phase(Some(p)).is_some())
                        .unwrap_or(true);
                if !valid {
                    return Err(AIError::invalid_request(
                        "Invalid Open Responses message metadata",
                    ));
                }
                Some(o.clone())
            }
            Some(_) => {
                return Err(AIError::invalid_request(
                    "Invalid Open Responses message metadata",
                ));
            }
        };
        let meta_item = metadata
            .as_ref()
            .and_then(|m| m.get("itemId"))
            .and_then(Value::as_str)
            .map(String::from);
        match message.role {
            Role::System => {
                if let Some(update) = &message.tools {
                    if let Some(handler) = changes.as_mut() {
                        input.extend(handler(update)?);
                    }
                    if message.content.is_empty() {
                        continue;
                    }
                }
                if let Some(update) = effort_update(message) {
                    if input
                        .last()
                        .and_then(|l| l.get("type"))
                        .and_then(Value::as_str)
                        == Some("configuration_update")
                    {
                        input.pop();
                    }
                    input.push(json!({"type": "configuration_update", "reasoning": {"effort": update.effort.clone().unwrap_or_else(|| DEFAULT_EFFORT.into())}}));
                    continue;
                }
                let texts = shared::system_update_text(adapter.name, message)?;
                input.push(json!({"type": "message", "role": "developer", "content": shared::join_text(texts.iter().map(|t| t.text.as_str()))}));
            }
            Role::User => {
                let mut content = vec![];
                for part in &message.content {
                    match part {
                        ContentPart::Text(t) => {
                            content.push(json!({"type": "input_text", "text": t.text}))
                        }
                        ContentPart::Media(m) => content.push(lower_media(m, request, adapter)?),
                        _ => {
                            return Err(unsupported_content(
                                adapter.name,
                                Role::User,
                                &["text", "media"],
                            ));
                        }
                    }
                }
                if !content.is_empty() {
                    let mut o = Object::new();
                    o.insert("type".into(), json!("message"));
                    o.insert("role".into(), json!("user"));
                    o.insert("content".into(), Value::Array(content));
                    if let Some(id) = &meta_item {
                        o.insert("id".into(), json!(id));
                    }
                    if let Some(status) = metadata.as_ref().and_then(|m| m.get("status")) {
                        o.insert("status".into(), status.clone());
                    }
                    input.push(Value::Object(o));
                }
            }
            Role::Assistant => {
                let message_phase_value = metadata.as_ref().and_then(|m| m.get("phase")).cloned();
                let mut text_parts: Vec<&TextPart> = vec![];
                let mut reasoning_index: BTreeMap<String, usize> = BTreeMap::new();
                let mut hosted_ids: HashSet<String> = HashSet::new();
                let flush = |text_parts: &mut Vec<&TextPart>, input: &mut Vec<Value>| {
                    if text_parts.is_empty() {
                        return;
                    }
                    struct Group {
                        id: Option<String>,
                        phase: Option<Value>,
                        parts: Vec<String>,
                    }
                    let mut groups: Vec<Group> = vec![];
                    for part in text_parts.iter() {
                        let pm = part.provider_metadata.as_ref().and_then(|pm| pm.get(&key));
                        let id = item_id(part.provider_metadata.as_ref(), &key)
                            .or_else(|| meta_item.clone());
                        let part_phase = message_phase(pm.and_then(|m| m.get("phase")));
                        let phase = if part_phase.is_none() {
                            message_phase_value.clone()
                        } else {
                            part_phase
                        };
                        match groups.last_mut() {
                            Some(g) if g.id == id && g.phase == phase => {
                                g.parts.push(part.text.clone())
                            }
                            _ => groups.push(Group {
                                id,
                                phase,
                                parts: vec![part.text.clone()],
                            }),
                        }
                    }
                    for g in groups {
                        let mut o = Object::new();
                        o.insert("type".into(), json!("message"));
                        if let Some(id) = g.id {
                            o.insert("id".into(), json!(id));
                        }
                        o.insert("role".into(), json!("assistant"));
                        o.insert("status".into(), json!("completed"));
                        o.insert(
                            "content".into(),
                            Value::Array(
                                g.parts
                                    .iter()
                                    .map(|t| json!({"type": "output_text", "text": t}))
                                    .collect(),
                            ),
                        );
                        if let Some(p) = g.phase {
                            o.insert("phase".into(), p);
                        }
                        input.push(Value::Object(o));
                    }
                    text_parts.clear();
                };
                for part in &message.content {
                    match part {
                        ContentPart::Compaction(c) => {
                            flush(&mut text_parts, &mut input);
                            if c.provider != request.model.provider || c.encrypted.is_none() {
                                return Err(AIError::invalid_request(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            }
                            let mut o = Object::new();
                            o.insert("type".into(), json!("compaction"));
                            if let Some(id) = &c.id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert(
                                "encrypted_content".into(),
                                json!(c.encrypted.clone().unwrap()),
                            );
                            input.push(Value::Object(o));
                        }
                        ContentPart::Text(t) => text_parts.push(t),
                        ContentPart::Reasoning(r) => {
                            flush(&mut text_parts, &mut input);
                            let Some(meta) = r
                                .provider_metadata
                                .as_ref()
                                .and_then(|pm| pm.get(&key))
                                .and_then(Value::as_object)
                            else {
                                continue;
                            };
                            let id = item_id(r.provider_metadata.as_ref(), &key);
                            let encrypted = match meta.get("reasoningEncryptedContent") {
                                Some(Value::String(s)) => Some(Value::String(s.clone())),
                                Some(Value::Null) => Some(Value::Null),
                                _ => None,
                            };
                            let has_encrypted = encrypted
                                .as_ref()
                                .and_then(Value::as_str)
                                .map(|s| !s.is_empty())
                                .unwrap_or(false);
                            if r.text.is_empty() && !has_encrypted {
                                continue;
                            }
                            let summary: Vec<Value> = if r.text.is_empty() {
                                vec![]
                            } else {
                                vec![json!({"type": "summary_text", "text": r.text})]
                            };
                            if let Some(existing) =
                                id.as_ref().and_then(|i| reasoning_index.get(i)).copied()
                            {
                                let item = input[existing].as_object_mut().unwrap();
                                item.get_mut("summary")
                                    .unwrap()
                                    .as_array_mut()
                                    .unwrap()
                                    .extend(summary);
                                if let Some(Value::String(s)) = &encrypted {
                                    item.insert("encrypted_content".into(), json!(s));
                                }
                                continue;
                            }
                            let mut o = Object::new();
                            o.insert("type".into(), json!("reasoning"));
                            if let Some(id) = &id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert("summary".into(), Value::Array(summary));
                            if let Some(e) = encrypted {
                                o.insert("encrypted_content".into(), e);
                            }
                            if let Some(id) = id {
                                reasoning_index.insert(id, input.len());
                            }
                            input.push(Value::Object(o));
                        }
                        ContentPart::ToolCall(c) => {
                            flush(&mut text_parts, &mut input);
                            if c.provider_executed == Some(true) {
                                continue;
                            }
                            // The item id only survives when the call goes out as the type it arrived as.
                            let custom = custom_tool(&c.name, &c.namespace);
                            let id = if freeform::keeps_item_id(
                                c.provider_metadata.as_ref(),
                                &key,
                                custom.is_some(),
                            ) {
                                item_id(c.provider_metadata.as_ref(), &key)
                            } else {
                                None
                            };
                            let mut o = Object::new();
                            if let Some(custom) = custom {
                                o.insert("type".into(), json!("custom_tool_call"));
                                if let Some(id) = id {
                                    o.insert("id".into(), json!(id));
                                }
                                o.insert("call_id".into(), json!(c.id));
                                o.insert("name".into(), json!(c.name));
                                let header = c
                                    .provider_metadata
                                    .as_ref()
                                    .and_then(|pm| pm.get(&key))
                                    .and_then(|v| v.get("header"))
                                    .and_then(Value::as_str);
                                o.insert(
                                    "input".into(),
                                    json!(freeform::to_raw_with_header(custom, &c.input, header)),
                                );
                                o.insert("status".into(), json!("completed"));
                                input.push(Value::Object(o));
                                continue;
                            }
                            o.insert("type".into(), json!("function_call"));
                            if let Some(id) = id {
                                o.insert("id".into(), json!(id));
                            }
                            o.insert("call_id".into(), json!(c.id));
                            o.insert("name".into(), json!(c.name));
                            if let Some(ns) = &c.namespace {
                                o.insert("namespace".into(), json!(ns));
                            }
                            let input_value = if c.input.is_null() {
                                json!({})
                            } else {
                                c.input.clone()
                            };
                            o.insert("arguments".into(), json!(encode(&input_value)));
                            // Responses replays prior function calls as completed input items.
                            o.insert("status".into(), json!("completed"));
                            input.push(Value::Object(o));
                        }
                        ContentPart::ToolResult(r) if r.provider_executed == Some(true) => {
                            flush(&mut text_parts, &mut input);
                            let id = item_id(r.provider_metadata.as_ref(), &key);
                            let hosted = match &r.result {
                                ToolResultValue::Json(v)
                                    if is_builtin_hosted(v)
                                        || adapter
                                            .restore_hosted
                                            .map(|f| f(v))
                                            .unwrap_or(false) =>
                                {
                                    Some(v)
                                }
                                _ => None,
                            };
                            if let (Some(id), Some(h)) = (&id, hosted)
                                && h.get("id").and_then(Value::as_str) == Some(id.as_str())
                            {
                                if hosted_ids.insert(id.clone()) {
                                    input.push(h.clone());
                                }
                                continue;
                            }
                            let content: Vec<ToolContent> = match &r.result {
                                ToolResultValue::Content(items) => items.clone(),
                                other => vec![ToolContent::Text {
                                    text: tool_result_text(other),
                                }],
                            };
                            let lowered: Result<Vec<Value>, AIError> = content
                                .iter()
                                .map(|i| lower_content_item(i, request, adapter))
                                .collect();
                            input.push(
                                json!({"type": "message", "role": "user", "content": lowered?}),
                            );
                        }
                        ContentPart::Media(m) => {
                            flush(&mut text_parts, &mut input);
                            input.push(json!({"type": "message", "role": "user", "content": [lower_media(m, request, adapter)?]}));
                        }
                        _ => {
                            return Err(unsupported_content(
                                adapter.name,
                                Role::Assistant,
                                &["text", "reasoning", "tool-call", "tool-result", "media"],
                            ));
                        }
                    }
                }
                flush(&mut text_parts, &mut input);
            }
            Role::Tool => {
                for part in &message.content {
                    let ContentPart::ToolResult(r) = part else {
                        return Err(unsupported_content(
                            adapter.name,
                            Role::Tool,
                            &["tool-result"],
                        ));
                    };
                    let output = match &r.result {
                        ToolResultValue::Content(items) => Value::Array(
                            items
                                .iter()
                                .map(|i| lower_content_item(i, request, adapter))
                                .collect::<Result<Vec<_>, _>>()?,
                        ),
                        other => json!(tool_result_text(other)),
                    };
                    let kind = if custom_tool(&r.name, &r.namespace).is_some() {
                        "custom_tool_call_output"
                    } else {
                        "function_call_output"
                    };
                    input.push(json!({"type": kind, "call_id": r.id, "output": output}));
                }
            }
        }
    }
    Ok(input)
}

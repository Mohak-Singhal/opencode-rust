//! Assistant/tool-message lowering for Responses input items (extracted
//! from `lower.rs`; used by `lower_messages` in `lower/mod.rs`).

use std::collections::{BTreeMap, HashSet};

use serde_json::{Value, json};

use super::{
    LowerCtx, flush_text_parts, is_builtin_hosted, item_id, lower_content_item, lower_media,
};
use crate::error::AIError;
use crate::json::{Object, encode};
use crate::protocols::openai_freeform as freeform;
use crate::protocols::shared::{tool_result_text, unsupported_content};
use crate::types::{
    ContentPart, Message, ReasoningPart, Role, TextPart, ToolCallPart, ToolContent, ToolResultPart,
    ToolResultValue,
};

/// Mutable state while lowering one assistant message.
struct AssistantState<'a> {
    message_phase_value: Option<Value>,
    text_parts: Vec<&'a TextPart>,
    reasoning_index: BTreeMap<String, usize>,
    hosted_ids: HashSet<String>,
}

pub(super) fn lower_assistant(
    ctx: &LowerCtx<'_>,
    message: &Message,
    metadata: Option<&Object>,
    meta_item: &Option<String>,
    input: &mut Vec<Value>,
) -> Result<(), AIError> {
    let mut st = AssistantState {
        message_phase_value: metadata.and_then(|m| m.get("phase")).cloned(),
        text_parts: vec![],
        reasoning_index: BTreeMap::new(),
        hosted_ids: HashSet::new(),
    };
    macro_rules! flush {
        () => {
            flush_text_parts(
                &ctx.key,
                meta_item,
                &st.message_phase_value,
                &mut st.text_parts,
                input,
            )
        };
    }
    for part in &message.content {
        match part {
            ContentPart::Compaction(c) => {
                flush!();
                if c.provider != ctx.request.model.provider || c.encrypted.is_none() {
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
                    json!(c.encrypted.clone().expect("encrypted was checked above")),
                );
                input.push(Value::Object(o));
            }
            ContentPart::Text(t) => st.text_parts.push(t),
            ContentPart::Reasoning(r) => {
                flush!();
                lower_reasoning(&ctx.key, r, &mut st.reasoning_index, input);
            }
            ContentPart::ToolCall(c) => {
                flush!();
                lower_tool_call(ctx, c, input);
            }
            ContentPart::ToolResult(r) if r.provider_executed == Some(true) => {
                flush!();
                lower_hosted_tool_result(ctx, r, &mut st.hosted_ids, input)?;
            }
            ContentPart::Media(m) => {
                flush!();
                input.push(json!({"type": "message", "role": "user", "content": [lower_media(m, ctx.request, ctx.adapter)?]}));
            }
            _ => {
                return Err(unsupported_content(
                    ctx.adapter.name,
                    Role::Assistant,
                    &["text", "reasoning", "tool-call", "tool-result", "media"],
                ));
            }
        }
    }
    flush!();
    Ok(())
}

/// Replay a reasoning part, merging into an earlier item with the same id.
fn lower_reasoning(
    key: &str,
    r: &ReasoningPart,
    reasoning_index: &mut BTreeMap<String, usize>,
    input: &mut Vec<Value>,
) {
    let Some(meta) = r
        .provider_metadata
        .as_ref()
        .and_then(|pm| pm.get(key))
        .and_then(Value::as_object)
    else {
        return;
    };
    let id = item_id(r.provider_metadata.as_ref(), key);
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
        return;
    }
    let summary: Vec<Value> = if r.text.is_empty() {
        vec![]
    } else {
        vec![json!({"type": "summary_text", "text": r.text})]
    };
    if let Some(existing) = id.as_ref().and_then(|i| reasoning_index.get(i)).copied() {
        let item = input[existing]
            .as_object_mut()
            .expect("reasoning_index points at an object item we pushed");
        item.get_mut("summary")
            .expect("reasoning items are created with a summary")
            .as_array_mut()
            .expect("summary is an array")
            .extend(summary);
        if let Some(Value::String(s)) = &encrypted {
            item.insert("encrypted_content".into(), json!(s));
        }
        return;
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

/// Replay a client-executed tool call as a `function_call` or `custom_tool_call` item.
fn lower_tool_call(ctx: &LowerCtx<'_>, c: &ToolCallPart, input: &mut Vec<Value>) {
    let key = &ctx.key;
    if c.provider_executed == Some(true) {
        return;
    }
    // The item id only survives when the call goes out as the type it arrived as.
    let custom = ctx.custom_tool(&c.name, &c.namespace);
    let id = if freeform::keeps_item_id(c.provider_metadata.as_ref(), key, custom.is_some()) {
        item_id(c.provider_metadata.as_ref(), key)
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
            .and_then(|pm| pm.get(key))
            .and_then(|v| v.get("header"))
            .and_then(Value::as_str);
        o.insert(
            "input".into(),
            json!(freeform::to_raw_with_header(custom, &c.input, header)),
        );
        o.insert("status".into(), json!("completed"));
        input.push(Value::Object(o));
        return;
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

/// Replay a provider-executed tool result: the hosted item itself, or a user message of its content.
fn lower_hosted_tool_result(
    ctx: &LowerCtx<'_>,
    r: &ToolResultPart,
    hosted_ids: &mut HashSet<String>,
    input: &mut Vec<Value>,
) -> Result<(), AIError> {
    let id = item_id(r.provider_metadata.as_ref(), &ctx.key);
    let hosted = match &r.result {
        ToolResultValue::Json(v)
            if is_builtin_hosted(v)
                || ctx.adapter.restore_hosted.map(|f| f(v)).unwrap_or(false) =>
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
        return Ok(());
    }
    let content: Vec<ToolContent> = match &r.result {
        ToolResultValue::Content(items) => items.clone(),
        other => vec![ToolContent::Text {
            text: tool_result_text(other),
        }],
    };
    let lowered: Result<Vec<Value>, AIError> = content
        .iter()
        .map(|i| lower_content_item(i, ctx.request, ctx.adapter))
        .collect();
    input.push(json!({"type": "message", "role": "user", "content": lowered?}));
    Ok(())
}

pub(super) fn lower_tool_message(
    ctx: &LowerCtx<'_>,
    message: &Message,
    input: &mut Vec<Value>,
) -> Result<(), AIError> {
    for part in &message.content {
        let ContentPart::ToolResult(r) = part else {
            return Err(unsupported_content(
                ctx.adapter.name,
                Role::Tool,
                &["tool-result"],
            ));
        };
        let output = match &r.result {
            ToolResultValue::Content(items) => Value::Array(
                items
                    .iter()
                    .map(|i| lower_content_item(i, ctx.request, ctx.adapter))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            other => json!(tool_result_text(other)),
        };
        let kind = if ctx.custom_tool(&r.name, &r.namespace).is_some() {
            "custom_tool_call_output"
        } else {
            "function_call_output"
        };
        input.push(json!({"type": kind, "call_id": r.id, "output": output}));
    }
    Ok(())
}

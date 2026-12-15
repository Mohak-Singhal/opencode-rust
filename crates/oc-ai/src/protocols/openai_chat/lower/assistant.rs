//! Assistant/tool-message lowering with reasoning replay (extracted from
//! `openai_chat/lower.rs`; used by `lower_messages` there).

use serde_json::{Value, json};

use super::{
    Lowering, NAME, is_kimi_detail, known_details, lower_custom_tool_call, lower_detail,
    lower_function_tool_call, lower_media, text_content,
};
use crate::error::AIError;
use crate::json::Object;
use crate::protocols::shared;
use crate::protocols::shared::{tool_file_media, tool_result_text, unsupported_content};
use crate::types::{ContentPart, Message, ReasoningPart, Role, ToolResultValue};

/// What an assistant message replays of its reasoning parts.
struct ReasoningReplay {
    details: Option<Vec<Value>>,
    field: Option<String>,
    opaque: Option<String>,
    reasoning_text: Option<String>,
}

fn reasoning_replay(
    reasoning: &[&ReasoningPart],
    key: &str,
    configured: Option<&str>,
    require_reasoning: bool,
) -> ReasoningReplay {
    let text: String = reasoning.iter().map(|r| r.text.as_str()).collect();
    let part_details = |r: &ReasoningPart| -> Option<Vec<Value>> {
        r.provider_metadata
            .as_ref()
            .and_then(|pm| pm.get(key))
            .and_then(|m| m.get("reasoningDetails"))
            .and_then(Value::as_array)
            .cloned()
    };
    let details: Option<Vec<Value>> = if reasoning.iter().any(|r| part_details(r).is_some()) {
        let observed: Vec<Value> = reasoning
            .iter()
            .flat_map(|r| part_details(r).unwrap_or_default())
            .collect();
        Some(
            known_details(&observed)
                .into_iter()
                .map(lower_detail)
                .collect(),
        )
    } else {
        None
    };
    let observed_field = reasoning.iter().find_map(|r| {
        r.provider_metadata
            .as_ref()
            .and_then(|pm| pm.get(key))
            .and_then(|m| m.get("reasoningField"))
            .and_then(Value::as_str)
            .map(String::from)
    });
    let fully_structured = reasoning.iter().all(|r| part_details(r).is_some());
    let field: Option<String> =
        if configured.is_some() && (require_reasoning || !reasoning.is_empty()) {
            configured.map(String::from)
        } else if reasoning.is_empty() {
            require_reasoning.then(|| "reasoning_content".into())
        } else if observed_field.is_some() {
            observed_field
        } else if !fully_structured
            || require_reasoning
            || details
                .as_ref()
                .map(|d| d.iter().any(is_kimi_detail))
                .unwrap_or(false)
        {
            Some("reasoning_content".into())
        } else {
            None
        };
    // Interleaved reasoning yields one opaque value per segment; like the Copilot VS Code client, replay the
    // latest one with the concatenated reasoning text.
    let opaque = reasoning
        .iter()
        .filter_map(|r| {
            r.provider_metadata
                .as_ref()
                .and_then(|pm| pm.get(key))
                .and_then(|m| m.get("reasoningOpaque"))
                .and_then(Value::as_str)
        })
        .next_back()
        .map(String::from);
    let reasoning_text: Option<String> =
        if reasoning.is_empty() || (opaque.is_some() && text.is_empty()) {
            if require_reasoning {
                Some(String::new())
            } else {
                None
            }
        } else {
            Some(text)
        };
    ReasoningReplay {
        details,
        field,
        opaque,
        reasoning_text,
    }
}

pub(super) fn lower_assistant(
    message: &Message,
    configured: Option<&str>,
    require_reasoning: bool,
    l: &mut Lowering,
) -> Result<Object, AIError> {
    let mut content: Vec<Value> = vec![];
    let mut reasoning: Vec<&ReasoningPart> = vec![];
    let mut tool_calls: Vec<Value> = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => {
                let cc = l.cache(t.cache.as_ref());
                content.push(text_content(&t.text, cc));
            }
            ContentPart::Reasoning(r) => reasoning.push(r),
            // A call replays as the type its tool is declared with in this request.
            ContentPart::ToolCall(c) if l.custom.contains_key(&c.name) => {
                tool_calls.push(lower_custom_tool_call(c, l));
            }
            ContentPart::ToolCall(c) => {
                tool_calls.push(lower_function_tool_call(c, l));
            }
            _ => {
                return Err(unsupported_content(
                    NAME,
                    Role::Assistant,
                    &["text", "reasoning", "tool-call"],
                ));
            }
        }
    }
    let ReasoningReplay {
        details,
        field,
        opaque,
        reasoning_text,
    } = reasoning_replay(&reasoning, &l.key, configured, require_reasoning);
    let mut result = Object::new();
    result.insert("role".into(), json!("assistant"));
    let content_value = if content.iter().any(|c| c.get("cache_control").is_some()) {
        Value::Array(content)
    } else if content.is_empty() && !tool_calls.is_empty() {
        Value::Null
    } else {
        Value::String(
            content
                .iter()
                .map(|c| c["text"].as_str().unwrap_or("").to_string())
                .collect(),
        )
    };
    result.insert("content".into(), content_value);
    if !tool_calls.is_empty() {
        result.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    // A model that declares a different reasoning field reads reasoning there, so structured details and opaque
    // values from earlier turns (including another model served under the same provider metadata key) are not
    // replayed.
    let replays_structured = configured.is_none_or(|c| c == "reasoning_details");
    if let Some(d) = details.filter(|_| replays_structured) {
        result.insert("reasoning_details".into(), Value::Array(d));
    }
    if let Some(opaque) = opaque.filter(|_| replays_structured) {
        result.insert("reasoning_opaque".into(), json!(opaque));
    }
    // `reasoning_details` is the structured list itself, so scalar text is never written over it.
    if let (Some(field), Some(text)) = (field, reasoning_text)
        && field != "reasoning_details"
    {
        result.insert(field, json!(text));
    }
    Ok(result)
}

fn tool_message(id: String, text: String, cc: Option<Value>) -> Value {
    match cc {
        None => json!({"role": "tool", "tool_call_id": id, "content": text}),
        Some(cc) => {
            json!({"role": "tool", "tool_call_id": id, "content": [text_content(&text, Some(cc))]})
        }
    }
}

pub(super) fn lower_tool_messages(
    message: &Message,
    l: &mut Lowering,
) -> Result<(Vec<Value>, Vec<Value>), AIError> {
    let mut messages = vec![];
    let mut attachments = vec![];
    for part in &message.content {
        let ContentPart::ToolResult(r) = part else {
            return Err(unsupported_content(NAME, Role::Tool, &["tool-result"]));
        };
        let id = l.tool_call_id(&r.id);
        match &r.result {
            ToolResultValue::Content(items) => {
                let (texts, files) = shared::content_text_and_files(items);
                let cc = l.cache(r.cache.as_ref());
                messages.push(tool_message(id, texts.join("\n"), cc));
                for (uri, mime, name) in files {
                    attachments.push(lower_media(&tool_file_media(uri, mime, name))?);
                }
            }
            other => {
                let cc = l.cache(r.cache.as_ref());
                messages.push(tool_message(id, tool_result_text(other), cc));
            }
        }
    }
    Ok((messages, attachments))
}

//! Lowering of the canonical request into Mistral chat messages.

use super::NAME;
use crate::error::AIError;
use crate::json::{Object, encode};
use crate::protocols::shared::{
    self, MistralIdNormalizer, tool_file_media, tool_result_text, unsupported_content,
    wrapped_system_update,
};
use crate::types::*;
use serde_json::{Value, json};

fn is_thinking_content(value: Option<&Value>) -> bool {
    let Some(o) = value.and_then(Value::as_object) else {
        return false;
    };
    o.get("type").and_then(Value::as_str) == Some("thinking")
        && o.get("thinking")
            .and_then(Value::as_array)
            .map(|units| {
                units.iter().all(|u| {
                    u.is_object()
                        && u.get("type").map(Value::is_string).unwrap_or(true)
                        && u.get("text").map(Value::is_string).unwrap_or(true)
                })
            })
            .unwrap_or(false)
}

fn native_thinking(part: &ReasoningPart) -> Option<&Value> {
    part.provider_metadata
        .as_ref()
        .and_then(|pm| pm.get("mistral"))
        .and_then(|m| m.get("thinking"))
        .filter(|t| is_thinking_content(Some(t)))
}

fn lower_media(part: &MediaPart) -> Result<Value, AIError> {
    let media_type = part.media.media_type();
    let mime = media_type.to_lowercase();
    let url = match part.media.url_value() {
        Some(u) => u.to_string(),
        None => shared::require_inline_media(NAME, &part.media)?.data_url,
    };
    if mime.starts_with("image/") {
        return Ok(json!({"type": "image_url", "image_url": url}));
    }
    if mime == "application/pdf" {
        return Ok(json!({"type": "document_url", "document_url": url}));
    }
    Err(AIError::invalid_request(format!(
        "Mistral Chat does not support media type {media_type}"
    )))
}

fn lower_user_message(message: &Message) -> Result<Value, AIError> {
    let mut content = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => content.push(json!({"type": "text", "text": t.text})),
            ContentPart::Media(m) => content.push(lower_media(m)?),
            _ => return Err(unsupported_content(NAME, Role::User, &["text", "media"])),
        }
    }
    Ok(
        if content
            .iter()
            .all(|c| c.get("type").and_then(Value::as_str) == Some("text"))
        {
            let joined: String = content
                .iter()
                .map(|c| c["text"].as_str().unwrap_or("").to_string())
                .collect();
            json!({"role": "user", "content": joined})
        } else {
            json!({"role": "user", "content": content})
        },
    )
}

/// None when the message has nothing to replay (no text, tool calls or native thinking).
fn lower_assistant_message(
    message: &Message,
    normalizer: &mut MistralIdNormalizer,
) -> Result<Option<Value>, AIError> {
    let has_tool_calls = message
        .content
        .iter()
        .any(|p| matches!(p, ContentPart::ToolCall(_)));
    let has_native = message
        .content
        .iter()
        .any(|p| matches!(p, ContentPart::Reasoning(r) if native_thinking(r).is_some()));
    let text: String = message
        .content
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if !has_tool_calls && !has_native && text.trim().is_empty() {
        return Ok(None);
    }
    let structured = has_native;
    let mut content = vec![];
    let mut texts: Vec<&str> = vec![];
    let mut tool_calls = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => {
                if structured {
                    content.push(json!({"type": "text", "text": t.text}));
                } else {
                    texts.push(&t.text);
                }
            }
            // Reasoning without native Mistral thinking is not replayed.
            ContentPart::Reasoning(r) => {
                if let (true, Some(native)) = (structured, native_thinking(r)) {
                    content.push(native.clone());
                }
            }
            ContentPart::ToolCall(c) => {
                tool_calls.push(json!({"id": normalizer.normalize(&c.id), "type": "function", "function": {"name": c.name, "arguments": encode(&c.input)}}));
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
    let mut o = Object::new();
    o.insert("role".into(), json!("assistant"));
    o.insert(
        "content".into(),
        if structured {
            Value::Array(content)
        } else {
            json!(texts.concat())
        },
    );
    if !tool_calls.is_empty() {
        o.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    Ok(Some(Value::Object(o)))
}

fn lower_tool_messages(
    message: &Message,
    normalizer: &mut MistralIdNormalizer,
    messages: &mut Vec<Value>,
) -> Result<(), AIError> {
    for part in &message.content {
        let ContentPart::ToolResult(r) = part else {
            return Err(unsupported_content(NAME, Role::Tool, &["tool-result"]));
        };
        let content = match &r.result {
            ToolResultValue::Content(items) => {
                let mut content = vec![];
                for item in items {
                    match item {
                        ToolContent::Text { text } => {
                            content.push(json!({"type": "text", "text": text}))
                        }
                        ToolContent::File { uri, mime, name } => {
                            content.push(lower_media(&tool_file_media(uri, mime, name.as_deref()))?)
                        }
                    }
                }
                if content
                    .iter()
                    .any(|c| c.get("type").and_then(Value::as_str) != Some("text"))
                {
                    Value::Array(content)
                } else {
                    json!(
                        content
                            .iter()
                            .map(|c| c["text"].as_str().unwrap_or("").to_string())
                            .collect::<String>()
                    )
                }
            }
            other => json!(tool_result_text(other)),
        };
        messages.push(json!({"role": "tool", "tool_call_id": normalizer.normalize(&r.id), "name": r.name, "content": content}));
    }
    Ok(())
}

pub(super) fn lower_messages(request: &LLMRequest) -> Result<Vec<Value>, AIError> {
    let mut normalizer = MistralIdNormalizer::new(request);
    let mut messages = vec![];
    if !request.system.is_empty() {
        let content = if request.system.len() == 1 {
            json!(request.system[0].text)
        } else {
            Value::Array(
                request
                    .system
                    .iter()
                    .map(|p| json!({"type": "text", "text": p.text}))
                    .collect(),
            )
        };
        messages.push(json!({"role": "system", "content": content}));
    }
    for message in &request.messages {
        match message.role {
            Role::System => {
                let update = wrapped_system_update(NAME, message)?;
                messages.push(json!({"role": "user", "content": update.text}));
            }
            Role::User => {
                messages.push(lower_user_message(message)?);
            }
            Role::Assistant => {
                if let Some(assistant) = lower_assistant_message(message, &mut normalizer)? {
                    messages.push(assistant);
                }
            }
            Role::Tool => {
                lower_tool_messages(message, &mut normalizer, &mut messages)?;
            }
        }
    }
    if let Some(Value::Object(trailing)) = messages.last_mut()
        && trailing.get("role").and_then(Value::as_str) == Some("assistant")
        && !trailing.contains_key("tool_calls")
    {
        trailing.insert("prefix".into(), json!(true));
    }
    Ok(messages)
}

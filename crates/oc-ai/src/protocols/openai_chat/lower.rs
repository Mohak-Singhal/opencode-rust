//! Lowering of messages, media and reasoning details into Chat Completions messages.

use super::{AssistantHook, NAME};
use crate::error::AIError;
use crate::json::{Object, encode};
use crate::protocols::openai_freeform as freeform;
use crate::protocols::openai_freeform::Custom;
use crate::protocols::shared;
use crate::protocols::shared::{
    CacheControl, tool_file_media, tool_result_text, unsupported_content, wrapped_system_update,
};
use crate::types::{
    CacheHint, ContentPart, LLMRequest, MediaPart, Message, ReasoningPart, Role, ToolCallPart,
    ToolResultValue,
};
use indexmap::IndexMap;
use serde_json::{Value, json};

pub(super) struct Lowering<'a> {
    pub(super) cc: Option<CacheControl>,
    pub(super) key: String,
    /// Custom tools in this request, by flattened name.
    pub(super) custom: IndexMap<String, Custom>,
    pub(super) model_lower: String,
    pub(super) mistral: bool,
    pub(super) request: &'a LLMRequest,
}

impl Lowering<'_> {
    pub(super) fn cache(&mut self, hint: Option<&CacheHint>) -> Option<Value> {
        self.cc.as_mut().and_then(|cc| cc.mark(hint))
    }
    fn tool_call_id(&self, id: &str) -> String {
        if self.mistral {
            let mut s: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(9)
                .collect();
            while s.chars().count() < 9 {
                s.push('0');
            }
            return s;
        }
        if self.model_lower.contains("claude") {
            return id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
        }
        let provider = self.request.model.provider.as_str();
        if provider == "openai" || provider == "azure" || self.model_lower.starts_with("openai/") {
            // JS `slice` on UTF-16 units; ids are ASCII in practice.
            return id.chars().take(40).collect();
        }
        id.to_string()
    }
}

fn text_content(text: &str, cc: Option<Value>) -> Value {
    let mut o = Object::new();
    o.insert("type".into(), json!("text"));
    o.insert("text".into(), json!(text));
    if let Some(cc) = cc {
        o.insert("cache_control".into(), cc);
    }
    Value::Object(o)
}

fn lower_media(part: &MediaPart) -> Result<Value, AIError> {
    let media_type = part.media.media_type();
    if media_type.to_lowercase() == "application/pdf" {
        let inline = shared::require_inline_media(NAME, &part.media)?;
        return Ok(
            json!({"type": "file", "file": {"filename": part.filename.clone().unwrap_or_else(|| "document.pdf".into()), "file_data": inline.data_url}}),
        );
    }
    let kind = part.media.kind();
    if kind != crate::media::MediaKind::Image && kind != crate::media::MediaKind::Video {
        return Err(AIError::invalid_request(format!(
            "OpenAI Chat does not support media type {media_type}"
        )));
    }
    let url = match part.media.url_value() {
        Some(u) => u.to_string(),
        None => shared::require_inline_media(NAME, &part.media)?.data_url,
    };
    if kind == crate::media::MediaKind::Video {
        return Ok(json!({"type": "video_url", "video_url": {"url": url}}));
    }
    Ok(json!({"type": "image_url", "image_url": {"url": url}}))
}

fn is_kimi_detail(detail: &Value) -> bool {
    matches!(
        detail.get("type").and_then(Value::as_str),
        Some("summary" | "encrypted")
    )
}

/// Decode a known reasoning detail (`ReasoningDetail` union); `None` for unknown shapes.
fn decode_detail(detail: &Value) -> Option<Value> {
    let o = detail.as_object()?;
    let kind = o.get("type")?.as_str()?;
    let opt_str = |k: &str| o.get(k).map(|v| v.is_string()).unwrap_or(true);
    let opt_str_null = |k: &str| {
        o.get(k)
            .map(|v| v.is_string() || v.is_null())
            .unwrap_or(true)
    };
    let opt_num = |k: &str| o.get(k).map(Value::is_number).unwrap_or(true);
    match kind {
        "reasoning.text" | "reasoning.summary" | "reasoning.encrypted" => {
            let field_ok = match kind {
                "reasoning.text" => opt_str("text"),
                "reasoning.summary" => opt_str("summary"),
                _ => o.get("data").map(Value::is_string).unwrap_or(false),
            };
            if field_ok
                && opt_str_null("id")
                && opt_str("format")
                && opt_num("index")
                && opt_str_null("signature")
            {
                // Schema decoding re-orders declared fields first: type, <field>, id, format, index, signature, rest.
                let main = match kind {
                    "reasoning.text" => "text",
                    "reasoning.summary" => "summary",
                    _ => "data",
                };
                let mut out = Object::new();
                for k in ["type", main, "id", "format", "index", "signature"] {
                    if let Some(v) = o.get(k) {
                        out.insert(k.into(), v.clone());
                    }
                }
                for (k, v) in o {
                    if !out.contains_key(k) {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Some(Value::Object(out))
            } else {
                None
            }
        }
        "summary" => {
            let summary = o.get("summary")?.as_str()?;
            if !opt_num("index") {
                return None;
            }
            let mut out = Object::new();
            out.insert("type".into(), json!("summary"));
            out.insert("summary".into(), json!(summary));
            if let Some(i) = o.get("index") {
                out.insert("index".into(), i.clone());
            }
            Some(Value::Object(out))
        }
        "encrypted" => {
            let enc = o.get("encrypted")?.as_str()?;
            if !opt_num("index") {
                return None;
            }
            let mut out = Object::new();
            out.insert("type".into(), json!("encrypted"));
            out.insert("encrypted".into(), json!(enc));
            if let Some(i) = o.get("index") {
                out.insert("index".into(), i.clone());
            }
            Some(Value::Object(out))
        }
        _ => None,
    }
}

pub(super) fn known_details(details: &[Value]) -> Vec<Value> {
    details.iter().filter_map(decode_detail).collect()
}

fn lower_detail(detail: Value) -> Value {
    match detail.get("type").and_then(Value::as_str) {
        Some("summary") => json!({"type": "summary", "summary": detail["summary"].clone()}),
        Some("encrypted") => json!({"type": "encrypted", "encrypted": detail["encrypted"].clone()}),
        _ => detail,
    }
}

fn lower_user(message: &Message, l: &mut Lowering) -> Result<Value, AIError> {
    let mut content = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => {
                let cc = l.cache(t.cache.as_ref());
                content.push(text_content(&t.text, cc));
            }
            ContentPart::Media(m) => content.push(lower_media(m)?),
            _ => return Err(unsupported_content(NAME, Role::User, &["text", "media"])),
        }
    }
    if content.iter().all(|c| {
        c.get("type").and_then(Value::as_str) == Some("text") && c.get("cache_control").is_none()
    }) {
        let joined: String = content
            .iter()
            .map(|c| c["text"].as_str().unwrap_or("").to_string())
            .collect();
        return Ok(json!({"role": "user", "content": joined}));
    }
    Ok(json!({"role": "user", "content": content}))
}

/// A call replays as the type its tool is declared with in this request.
fn lower_custom_tool_call(c: &ToolCallPart, l: &Lowering) -> Value {
    let header = c
        .provider_metadata
        .as_ref()
        .and_then(|pm| pm.get(&l.key))
        .and_then(|v| v.get("header"))
        .and_then(Value::as_str);
    let raw = freeform::to_raw_with_header(&l.custom[&c.name], &c.input, header);
    json!({"id": l.tool_call_id(&c.id), "type": "custom", "custom": {"name": c.name, "input": raw}})
}

fn lower_function_tool_call(c: &ToolCallPart, l: &Lowering) -> Value {
    let mut o = Object::new();
    o.insert("id".into(), json!(l.tool_call_id(&c.id)));
    o.insert("type".into(), json!("function"));
    let input = if c.input.is_null() {
        json!({})
    } else {
        c.input.clone()
    };
    o.insert(
        "function".into(),
        json!({"name": c.name, "arguments": encode(&input)}),
    );
    let extra = c
        .provider_metadata
        .as_ref()
        .and_then(|pm| pm.get(&l.key))
        .and_then(|m| m.get("extraContent"));
    if let Some(sig) = extra
        .and_then(|e| e.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(Value::as_str)
    {
        o.insert(
            "extra_content".into(),
            json!({"google": {"thought_signature": sig}}),
        );
    }
    Value::Object(o)
}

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

fn lower_assistant(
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

fn lower_tool_messages(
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

pub(super) const MISTRAL_FAMILIES: &[&str] =
    &["mistral", "devstral", "codestral", "pixtral", "mixtral"];

pub(super) fn lower_messages(
    request: &LLMRequest,
    l: &mut Lowering,
    hook: Option<&AssistantHook>,
) -> Result<Vec<Value>, AIError> {
    let mut messages: Vec<Value> = vec![];
    if !request.system.is_empty() {
        if request.system.iter().any(|p| p.cache.is_some()) && l.cc.is_some() {
            let parts: Vec<Value> = request
                .system
                .iter()
                .map(|p| {
                    let cc = l.cache(p.cache.as_ref());
                    text_content(&p.text, cc)
                })
                .collect();
            messages.push(json!({"role": "system", "content": parts}));
        } else {
            messages.push(json!({"role": "system", "content": shared::join_text(request.system.iter().map(|p| p.text.as_str()))}));
        }
    }
    let compat = request.compat();
    let model_lower = request.model.id.to_lowercase();
    let require_reasoning = compat.require_reasoning.unwrap_or_else(|| {
        compat.reasoning_field.is_some()
            || request.model.provider == "deepseek"
            || request.base_url().to_lowercase().contains("deepseek.com")
            || model_lower.contains("deepseek")
    });
    let configured = compat.reasoning_field.clone();
    let require_assistant_after_tool = compat.require_assistant_after_tool.unwrap_or(l.mistral);
    let mut pending: Vec<Value> = vec![];

    fn bridge(messages: &mut Vec<Value>, enabled: bool) {
        if enabled
            && messages
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("tool")
        {
            messages.push(json!({"role": "assistant", "content": "Done."}));
        }
    }
    fn flush(messages: &mut Vec<Value>, pending: &mut Vec<Value>, enabled: bool) {
        if pending.is_empty() {
            return;
        }
        bridge(messages, enabled);
        messages.push(json!({"role": "user", "content": std::mem::take(pending)}));
    }

    for message in &request.messages {
        if message.role == Role::User {
            bridge(&mut messages, require_assistant_after_tool);
        }
        match message.role {
            Role::System => {
                let part = wrapped_system_update(NAME, message)?;
                let cc = l.cache(part.cache.as_ref());
                if !pending.is_empty() {
                    let mut content = std::mem::take(&mut pending);
                    content.push(text_content(&part.text, cc));
                    messages.push(json!({"role": "user", "content": content}));
                    continue;
                }
                let previous = messages
                    .last()
                    .filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
                    .cloned();
                match previous.as_ref().and_then(|p| p.get("content")) {
                    Some(Value::String(prev)) => {
                        let replacement = match cc {
                            Some(cc) => {
                                json!({"role": "user", "content": [text_content(prev, None), text_content(&part.text, Some(cc))]})
                            }
                            None => {
                                json!({"role": "user", "content": format!("{prev}\n{}", part.text)})
                            }
                        };
                        *messages.last_mut().expect("last message was matched above") = replacement;
                    }
                    Some(Value::Array(prev)) => {
                        let mut content = prev.clone();
                        content.push(text_content(&part.text, cc));
                        *messages.last_mut().expect("last message was matched above") =
                            json!({"role": "user", "content": content});
                    }
                    _ => messages.push(match cc {
                        Some(cc) => {
                            json!({"role": "user", "content": [text_content(&part.text, Some(cc))]})
                        }
                        None => json!({"role": "user", "content": part.text}),
                    }),
                }
            }
            Role::Assistant
                if message
                    .content
                    .iter()
                    .all(|p| matches!(p, ContentPart::Text(t) if t.text.trim().is_empty())) => {}
            Role::Tool => {
                let (lowered, attachments) = lower_tool_messages(message, l)?;
                messages.extend(lowered);
                pending.extend(attachments);
            }
            Role::User => {
                flush(&mut messages, &mut pending, require_assistant_after_tool);
                messages.push(lower_user(message, l)?);
            }
            Role::Assistant => {
                flush(&mut messages, &mut pending, require_assistant_after_tool);
                let mut lowered =
                    lower_assistant(message, configured.as_deref(), require_reasoning, l)?;
                if let Some(hook) = hook {
                    hook(message, &mut lowered);
                }
                messages.push(Value::Object(lowered));
            }
        }
    }
    flush(&mut messages, &mut pending, require_assistant_after_tool);
    Ok(messages)
}

pub(super) fn has_tool_history(messages: &[Message]) -> bool {
    messages.iter().any(|m| {
        m.role == Role::Tool
            || (m.role == Role::Assistant
                && m.content
                    .iter()
                    .any(|p| matches!(p, ContentPart::ToolCall(_))))
    })
}

//! Lowering of messages, media, tool results and tool choice into Anthropic content blocks.

use super::options::is_thinking_off;
use super::{DEFAULT_EFFORT, MIN_THINKING_BUDGET, NAME, invalid};
use crate::compile::effort_update;
use crate::error::AIError;
use crate::json::{Object, num};
use crate::protocols::shared;
use crate::protocols::shared::{
    Breakpoints, ToolChoiceMode, claude_version, fit_thinking_budget, match_tool_choice,
    supports_thinking_block_binding, tool_file_media, tool_result_text, unsupported_content,
    wrapped_system_update,
};
use crate::types::{
    CacheHint, ContentPart, LLMRequest, MediaPart, Message, ProviderMetadata, Role, ToolChoice,
    ToolContent, ToolResultPart, ToolResultValue,
};
use base64::Engine;
use serde_json::{Value, json};

pub(super) fn cache_control(bp: &mut Breakpoints, cache: Option<&CacheHint>) -> Option<Value> {
    let cache = cache?;
    if bp.remaining == 0 {
        bp.dropped += 1;
        return None;
    }
    bp.remaining -= 1;
    Some(match &cache.ttl {
        Some(ttl) => json!({"type": "ephemeral", "ttl": ttl}),
        None => json!({"type": "ephemeral"}),
    })
}

pub(super) fn with_cc(mut block: Object, cc: Option<Value>) -> Value {
    if let Some(cc) = cc {
        block.insert("cache_control".into(), cc);
    }
    Value::Object(block)
}

pub(super) fn text_block(text: &str, cc: Option<Value>) -> Value {
    let mut o = Object::new();
    o.insert("type".into(), json!("text"));
    o.insert("text".into(), json!(text));
    with_cc(o, cc)
}

pub fn scrub_tool_call_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn metadata_signature(pm: Option<&ProviderMetadata>, key: &str, field: &str) -> Option<String> {
    pm?.get(key)?
        .as_object()?
        .get(field)?
        .as_str()
        .map(String::from)
}

fn meta_obj(metadata: Option<&Object>) -> Option<&Object> {
    metadata
}

fn file_id(metadata: Option<&Object>) -> Option<String> {
    let m = meta_obj(metadata)?;
    if let Some(a) = m.get("anthropic").and_then(Value::as_object) {
        if let Some(s) = a.get("file_id").and_then(Value::as_str) {
            return Some(s.into());
        }
        if let Some(s) = a.get("fileId").and_then(Value::as_str) {
            return Some(s.into());
        }
    }
    m.get("file_id")
        .and_then(Value::as_str)
        .or_else(|| m.get("fileId").and_then(Value::as_str))
        .map(String::from)
}

fn transformations(metadata: Option<&Object>) -> Option<Value> {
    let m = meta_obj(metadata)?;
    let anthropic = m.get("anthropic").and_then(Value::as_object);
    let raw = anthropic
        .and_then(|a| a.get("transformations"))
        .filter(|v| !v.is_null())
        .or_else(|| m.get("transformations"));
    if let Some(r) = raw.and_then(Value::as_object)
        && let Some(v) = r.get("oversized_image").and_then(Value::as_str)
        && (v == "downsize" || v == "error")
    {
        return Some(json!({"oversized_image": v}));
    }
    if let Some(v) = anthropic
        .and_then(|a| a.get("oversized_image"))
        .and_then(Value::as_str)
        && (v == "downsize" || v == "error")
    {
        return Some(json!({"oversized_image": v}));
    }
    None
}

fn document_title(part: &MediaPart) -> Option<String> {
    if let Some(m) = part.metadata.as_ref() {
        if let Some(t) = m
            .get("anthropic")
            .and_then(Value::as_object)
            .and_then(|a| a.get("title"))
            .and_then(Value::as_str)
        {
            return Some(t.into());
        }
        if let Some(t) = m.get("title").and_then(Value::as_str) {
            return Some(t.into());
        }
    }
    part.filename.clone().filter(|f| !f.is_empty())
}

fn document_context(metadata: Option<&Object>) -> Option<String> {
    let m = metadata?;
    if let Some(c) = m
        .get("anthropic")
        .and_then(Value::as_object)
        .and_then(|a| a.get("context"))
        .and_then(Value::as_str)
    {
        return Some(c.into());
    }
    m.get("context").and_then(Value::as_str).map(String::from)
}

fn citations(metadata: Option<&Object>) -> Option<Value> {
    let m = metadata?;
    let raw = match m.get("anthropic").and_then(Value::as_object) {
        Some(a) => a
            .get("citations")
            .filter(|v| !v.is_null())
            .or_else(|| m.get("citations")),
        None => m.get("citations"),
    };
    let enabled = raw?.as_object()?.get("enabled")?.as_bool()?;
    Some(json!({ "enabled": enabled }))
}

fn image_block(source: Value, cc: Option<Value>, part: &MediaPart) -> Value {
    let mut o = Object::new();
    o.insert("type".into(), json!("image"));
    o.insert("source".into(), source);
    if let Some(cc) = cc {
        o.insert("cache_control".into(), cc);
    }
    if let Some(t) = transformations(part.metadata.as_ref()) {
        o.insert("transformations".into(), t);
    }
    Value::Object(o)
}

fn document_block(source: Value, cc: Option<Value>, part: &MediaPart) -> Value {
    let mut o = Object::new();
    o.insert("type".into(), json!("document"));
    o.insert("source".into(), source);
    if let Some(cc) = cc {
        o.insert("cache_control".into(), cc);
    }
    if let Some(t) = document_title(part) {
        o.insert("title".into(), json!(t));
    }
    if let Some(c) = document_context(part.metadata.as_ref()) {
        o.insert("context".into(), json!(c));
    }
    if let Some(c) = citations(part.metadata.as_ref()) {
        o.insert("citations".into(), c);
    }
    Value::Object(o)
}

fn lower_media(
    part: &MediaPart,
    request: &LLMRequest,
    bp: Option<&mut Breakpoints>,
) -> Result<Value, AIError> {
    let media_type = part.media.media_type();
    let mime = media_type.to_lowercase();
    let cc = match bp {
        Some(bp) => cache_control(bp, part.cache.as_ref()),
        None => None,
    };
    if mime.starts_with("video/") {
        let source = match part.media.inline() {
            Some(inline) => json!({"type": "base64", "media_type": mime, "data": inline.base64}),
            None => match shared::media_reference(
                &part.media,
                Some(&request.model.provider),
                "Messages video",
            )? {
                shared::MediaReference::Ref(id) if !id.contains("://") => {
                    json!({"type": "file", "file_id": id})
                }
                shared::MediaReference::Ref(value)
                | shared::MediaReference::Url(value)
                | shared::MediaReference::DataUrl(value) => {
                    json!({"type": "url", "url": value})
                }
            },
        };
        let mut o = Object::new();
        o.insert("type".into(), json!("video"));
        o.insert("source".into(), source);
        if let Some(cc) = cc {
            o.insert("cache_control".into(), cc);
        }
        return Ok(Value::Object(o));
    }
    if let Some(id) = file_id(part.metadata.as_ref()) {
        let source = json!({"type": "file", "file_id": id});
        return Ok(if mime.starts_with("image/") {
            image_block(source, cc, part)
        } else {
            document_block(source, cc, part)
        });
    }
    if let Some(url) = part.media.url_value().map(str::trim) {
        let lower = url.to_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            if mime.starts_with("image/") {
                return Ok(image_block(json!({"type": "url", "url": url}), cc, part));
            }
            if mime == "application/pdf" {
                return Ok(document_block(json!({"type": "url", "url": url}), cc, part));
            }
        }
    }
    let inline = shared::require_inline_media(NAME, &part.media)?;
    if mime == "text/plain" {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(inline.base64.trim())
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        return Ok(document_block(
            json!({"type": "text", "media_type": "text/plain", "data": text}),
            cc,
            part,
        ));
    }
    if inline.mime == "application/pdf" {
        return Ok(document_block(
            json!({"type": "base64", "media_type": "application/pdf", "data": inline.base64}),
            cc,
            part,
        ));
    }
    if !inline.mime.starts_with("image/") {
        return Err(invalid(format!(
            "Anthropic Messages does not support media type {media_type}"
        )));
    }
    Ok(image_block(
        json!({"type": "base64", "media_type": inline.mime, "data": inline.base64}),
        cc,
        part,
    ))
}

fn lower_tool_result_content(
    part: &ToolResultPart,
    request: &LLMRequest,
) -> Result<Value, AIError> {
    match &part.result {
        ToolResultValue::Content(items) => {
            let mut out = vec![];
            for item in items {
                match item {
                    ToolContent::Text { text } => out.push(json!({"type": "text", "text": text})),
                    ToolContent::File { uri, mime, name } => {
                        out.push(lower_media(
                            &tool_file_media(uri, mime, name.as_deref()),
                            request,
                            None,
                        )?);
                    }
                }
            }
            Ok(Value::Array(out))
        }
        other => Ok(Value::String(tool_result_text(other))),
    }
}

fn require_thinking_signature(request: &LLMRequest) -> bool {
    if let Some(v) = request
        .model
        .compatibility
        .as_ref()
        .and_then(|c| c.require_signature)
    {
        return v;
    }
    let provider = request.model.provider.to_lowercase();
    let model = request.model.id.to_lowercase();
    let base = request.base_url().to_lowercase();
    if provider == "kimi-for-coding"
        || provider == "moonshotai"
        || provider == "moonshotai-cn"
        || model.starts_with("kimi-")
        || base.contains("api.kimi.com/coding")
        || base.contains("api.moonshot.ai/anthropic")
        || base.contains("api.moonshot.cn/anthropic")
    {
        return false;
    }
    if provider.contains("xiaomi") || model.contains("mimo") || base.contains("xiaomimimo.com") {
        return false;
    }
    if model.starts_with("qwen") || model.starts_with("minimax-") {
        return false;
    }
    true
}

fn supports_native_system_updates(request: &LLMRequest) -> bool {
    match claude_version(&request.model.id) {
        None => false,
        Some(v) if v.family == "opus" && v.major == 4 => v.minor >= 8,
        Some(v) => v.major >= 5,
    }
}

fn accepts_native_system_after(message: Option<&Value>) -> bool {
    let Some(m) = message else { return false };
    match m.get("role").and_then(Value::as_str) {
        Some("user") => true,
        Some("assistant") => {
            m.get("content")
                .and_then(Value::as_array)
                .and_then(|c| c.last())
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str)
                == Some("server_tool_use")
        }
        _ => false,
    }
}

fn splits_local_tool_results(messages: &[Message], index: usize) -> bool {
    let mut pending: Vec<&str> = vec![];
    for message in &messages[..index] {
        for part in &message.content {
            if message.role == Role::Assistant
                && let ContentPart::ToolCall(c) = part
                && c.provider_executed != Some(true)
            {
                pending.push(&c.id);
            }
            if message.role == Role::Tool
                && let ContentPart::ToolResult(r) = part
            {
                pending.retain(|id| *id != r.id);
            }
        }
    }
    !pending.is_empty()
}

fn append_to_user_turn(messages: &mut Vec<Value>, block: Value) {
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
        && let Some(content) = last.get_mut("content").and_then(Value::as_array_mut)
    {
        content.push(block);
        return;
    }
    messages.push(json!({"role": "user", "content": [block]}));
}

pub(super) fn lower_messages(
    request: &LLMRequest,
    bp: &mut Breakpoints,
) -> Result<Vec<Value>, AIError> {
    let mut messages: Vec<Value> = vec![];
    let key = request.metadata_key();
    let hold = supports_native_system_updates(request);
    let mut held: Vec<&Message> = vec![];

    fn release(
        held: &mut Vec<&Message>,
        messages: &mut Vec<Value>,
        bp: &mut Breakpoints,
    ) -> Result<(), AIError> {
        let native = accepts_native_system_after(
            messages
                .iter()
                .rev()
                .find(|m| m.get("role").and_then(Value::as_str) != Some("system")),
        );
        for update in held.drain(..) {
            if native {
                let content = shared::system_update_text(NAME, update)?;
                let blocks: Vec<Value> = content
                    .iter()
                    .map(|p| text_block(&p.text, cache_control(bp, p.cache.as_ref())))
                    .collect();
                messages.push(json!({"role": "system", "content": blocks}));
            } else {
                let part = wrapped_system_update(NAME, update)?;
                let block = text_block(&part.text, cache_control(bp, part.cache.as_ref()));
                append_to_user_turn(messages, block);
            }
        }
        Ok(())
    }

    for (index, message) in request.messages.iter().enumerate() {
        match message.role {
            Role::System => {
                if let Some(update) = effort_update(message) {
                    messages.push(json!({"role": "system", "content": [], "output_config": {"effort": update.effort.clone().unwrap_or_else(|| DEFAULT_EFFORT.into())}}));
                    continue;
                }
                if splits_local_tool_results(&request.messages, index) {
                    return Err(invalid(
                        "Anthropic Messages system updates cannot split a local tool call from its tool result",
                    ));
                }
                if hold {
                    held.push(message);
                } else {
                    let part = wrapped_system_update(NAME, message)?;
                    let block = text_block(&part.text, cache_control(bp, part.cache.as_ref()));
                    append_to_user_turn(&mut messages, block);
                }
            }
            Role::User => {
                let mut content = vec![];
                for part in &message.content {
                    match part {
                        ContentPart::Text(t) => {
                            if t.text.trim().is_empty() {
                                continue;
                            }
                            content.push(text_block(&t.text, cache_control(bp, t.cache.as_ref())));
                        }
                        ContentPart::Media(m) => content.push(lower_media(m, request, Some(bp))?),
                        _ => return Err(unsupported_content(NAME, Role::User, &["text", "media"])),
                    }
                }
                if !content.is_empty() {
                    messages.push(json!({"role": "user", "content": content}));
                }
            }
            Role::Assistant => {
                let mut content = vec![];
                for part in &message.content {
                    match part {
                        ContentPart::Compaction(c) => {
                            if c.provider != request.model.provider || c.text.is_none() {
                                return Err(invalid(
                                    "Compaction state must be replayed to its originating provider and API",
                                ));
                            }
                            content.push(
                                json!({"type": "compaction", "content": c.text.clone().unwrap()}),
                            );
                        }
                        ContentPart::Text(t) => {
                            if t.text.trim().is_empty() {
                                continue;
                            }
                            content.push(text_block(&t.text, cache_control(bp, t.cache.as_ref())));
                        }
                        ContentPart::Reasoning(r) => {
                            let signature = r.encrypted.clone().or_else(|| {
                                metadata_signature(r.provider_metadata.as_ref(), &key, "signature")
                            });
                            let redacted = metadata_signature(
                                r.provider_metadata.as_ref(),
                                &key,
                                "redactedData",
                            );
                            if signature.is_none()
                                && let Some(data) = redacted
                            {
                                content.push(json!({"type": "redacted_thinking", "data": data}));
                                continue;
                            }
                            match signature.filter(|s| !s.trim().is_empty()) {
                                // Unsigned reasoning (model switches, interrupted
                                // responses) is replayed as unsigned thinking where the
                                // endpoint accepts it, and dropped otherwise.
                                None => {
                                    if !r.text.trim().is_empty() && !require_thinking_signature(request) {
                                        content.push(json!({"type": "thinking", "thinking": r.text, "signature": ""}));
                                    }
                                }
                                Some(sig) => content.push(json!({"type": "thinking", "thinking": r.text, "signature": sig})),
                            }
                        }
                        ContentPart::ToolCall(c) => {
                            let kind = if c.provider_executed == Some(true) {
                                "server_tool_use"
                            } else {
                                "tool_use"
                            };
                            let mut o = Object::new();
                            o.insert("type".into(), json!(kind));
                            o.insert("id".into(), json!(scrub_tool_call_id(&c.id)));
                            o.insert("name".into(), json!(c.name));
                            o.insert("input".into(), c.input.clone());
                            content.push(Value::Object(o));
                        }
                        ContentPart::ToolResult(r) if r.provider_executed == Some(true) => {
                            let wire = match r.name.as_str() {
                                "web_search" => "web_search_tool_result",
                                "code_execution" => "code_execution_tool_result",
                                "web_fetch" => "web_fetch_tool_result",
                                _ => {
                                    return Err(invalid(format!(
                                        "Anthropic Messages does not know how to round-trip server tool result for {}",
                                        r.name
                                    )));
                                }
                            };
                            let payload = r
                                .provider_metadata
                                .as_ref()
                                .and_then(|pm| pm.get(&key))
                                .and_then(|m| m.get("result"))
                                .filter(|v| !v.is_null())
                                .cloned()
                                .unwrap_or_else(|| result_value(&r.result));
                            content.push(json!({"type": wire, "tool_use_id": scrub_tool_call_id(&r.id), "content": payload}));
                        }
                        _ => {
                            return Err(invalid(
                                "Anthropic Messages assistant messages only support text, reasoning, and tool-call content for now",
                            ));
                        }
                    }
                }
                if content.is_empty() {
                    continue;
                }
                release(&mut held, &mut messages, bp)?;
                messages.push(json!({"role": "assistant", "content": content}));
            }
            Role::Tool => {
                let mut content = vec![];
                for part in &message.content {
                    let ContentPart::ToolResult(r) = part else {
                        return Err(unsupported_content(NAME, Role::Tool, &["tool-result"]));
                    };
                    let mut o = Object::new();
                    o.insert("type".into(), json!("tool_result"));
                    o.insert("tool_use_id".into(), json!(scrub_tool_call_id(&r.id)));
                    o.insert("content".into(), lower_tool_result_content(r, request)?);
                    if matches!(r.result, ToolResultValue::Error(_)) {
                        o.insert("is_error".into(), json!(true));
                    }
                    if let Some(cc) = cache_control(bp, r.cache.as_ref()) {
                        o.insert("cache_control".into(), cc);
                    }
                    content.push(Value::Object(o));
                }
                let merge = messages
                    .last()
                    .map(|m| {
                        m.get("role").and_then(Value::as_str) == Some("user")
                            && m.get("content")
                                .and_then(Value::as_array)
                                .map(|c| {
                                    c.iter().all(|b| {
                                        b.get("type").and_then(Value::as_str) == Some("tool_result")
                                    })
                                })
                                .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if merge {
                    messages.last_mut().unwrap()["content"]
                        .as_array_mut()
                        .unwrap()
                        .extend(content);
                } else {
                    messages.push(json!({"role": "user", "content": content}));
                }
            }
        }
    }
    release(&mut held, &mut messages, bp)?;
    Ok(messages)
}

fn result_value(result: &ToolResultValue) -> Value {
    match result {
        ToolResultValue::Json(v) | ToolResultValue::Text(v) | ToolResultValue::Error(v) => {
            v.clone()
        }
        ToolResultValue::Content(c) => serde_json::to_value(c).unwrap_or(Value::Null),
    }
}

/// `supportsEffortUpdates`.
pub fn supports_effort_updates(request: &LLMRequest) -> bool {
    if is_thinking_off(request.po("thinking")) {
        return false;
    }
    if let Some(v) = request
        .model
        .compatibility
        .as_ref()
        .and_then(|c| c.supports_effort_updates)
    {
        return v;
    }
    match claude_version(&request.model.id) {
        None => false,
        Some(v) if v.family == "opus" && v.major >= 5 => true,
        Some(v) => v.major > 5 || (v.major == 5 && v.minor >= 1),
    }
}

pub(super) fn thinking_off_obj(t: &Object) -> bool {
    matches!(
        t.get("type").and_then(Value::as_str),
        Some("disabled" | "between_tools")
    )
}

pub(super) fn apply_thinking_binding_default(
    request: &LLMRequest,
    thinking: Option<Object>,
) -> Option<Object> {
    if let Some(t) = &thinking
        && thinking_off_obj(t)
    {
        return thinking;
    }
    if !supports_thinking_block_binding(request) {
        return thinking;
    }
    let mut out = thinking.clone().unwrap_or_else(|| {
        let mut o = Object::new();
        o.insert("type".into(), json!("adaptive"));
        o
    });
    let mut binding = Object::new();
    binding.insert("prefix_mismatch_behavior".into(), json!("drop_block"));
    if let Some(existing) = thinking
        .as_ref()
        .and_then(|t| t.get("block_binding"))
        .and_then(Value::as_object)
    {
        for (k, v) in existing {
            binding.insert(k.clone(), v.clone());
        }
    }
    out.insert("block_binding".into(), Value::Object(binding));
    Some(out)
}

pub(super) fn fit_thinking(thinking: Option<Object>, max_tokens: f64) -> Option<Object> {
    let mut t = thinking?;
    if t.get("type").and_then(Value::as_str) == Some("enabled")
        && let Some(b) = t.get("budget_tokens").and_then(Value::as_f64)
    {
        t.insert(
            "budget_tokens".into(),
            num(fit_thinking_budget(
                b,
                Some(max_tokens),
                MIN_THINKING_BUDGET,
            )),
        );
    }
    Some(t)
}

pub(super) fn lower_tool_choice(choice: &ToolChoice) -> Result<Value, AIError> {
    let mode = match_tool_choice(NAME, choice)?;
    let mut o = Object::new();
    match mode {
        ToolChoiceMode::Auto => {
            o.insert("type".into(), json!("auto"));
        }
        ToolChoiceMode::None => {
            o.insert("type".into(), json!("none"));
            return Ok(Value::Object(o));
        }
        ToolChoiceMode::Required => {
            o.insert("type".into(), json!("any"));
        }
        ToolChoiceMode::Tool(name) => {
            o.insert("type".into(), json!("tool"));
            o.insert("name".into(), json!(name));
        }
    }
    if let Some(d) = choice.disable_parallel_tool_use {
        o.insert("disable_parallel_tool_use".into(), json!(d));
    }
    Ok(Value::Object(o))
}

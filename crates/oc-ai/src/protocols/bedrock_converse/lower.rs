//! Lowering of messages and media into Converse content blocks, with the cache-point budget.

use super::{CAP, CLAUDE_5M, LEGACY_CLAUDE, NAME};
use crate::error::AIError;
use crate::json::encode;
use crate::protocols::shared;
use crate::protocols::shared::{
    MistralIdNormalizer, tool_file_media, tool_result_text, unsupported_content,
    wrapped_system_update,
};
use crate::types::{
    CacheHint, ContentPart, LLMRequest, MediaPart, Message, ProviderMetadata, Role, ToolContent,
    ToolResultValue,
};
use base64::Engine;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;

pub(super) struct CacheBudget {
    remaining: u32,
    pub(super) dropped: u32,
    supported: bool,
    ttl1h: bool,
}

impl CacheBudget {
    pub(super) fn new(model_id: &str, cache_format: Option<&str>) -> Self {
        let short = CLAUDE_5M.iter().any(|id| model_id.contains(id));
        Self {
            remaining: CAP,
            dropped: 0,
            // An explicit Anthropic cache format opts opaque IDs such as application inference profile
            // ARNs in. Assume modern Claude releases retain caching support; older generations need an
            // explicit exception. Other model families use implicit caching where available.
            supported: cache_format == Some("anthropic")
                || (model_id.contains("anthropic.claude-")
                    && (short || !LEGACY_CLAUDE.iter().any(|id| model_id.contains(id)))),
            ttl1h: !short,
        }
    }
    pub(super) fn block(&mut self, cache: Option<&CacheHint>) -> Option<Value> {
        if !self.supported {
            return None;
        }
        let cache = cache?;
        if self.remaining == 0 {
            self.dropped += 1;
            return None;
        }
        self.remaining -= 1;
        // Older Claude releases cache for five minutes only, so a one-hour request falls back to the default.
        let ttl = cache
            .ttl
            .as_deref()
            .filter(|ttl| !(*ttl == "1h" && !self.ttl1h));
        Some(match ttl {
            Some(ttl) => json!({"cachePoint": {"type": "default", "ttl": ttl}}),
            None => json!({"cachePoint": {"type": "default"}}),
        })
    }
    pub(super) fn text(&mut self, text: &str, cache: Option<&CacheHint>) -> Vec<Value> {
        let mut out = vec![json!({"text": text})];
        if let Some(b) = self.block(cache) {
            out.push(b);
        }
        out
    }
}

fn image_format(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    })
}

fn document_format(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/pdf" => "pdf",
        "text/csv" => "csv",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/markdown" => "md",
        _ => return None,
    })
}

static EXT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\.[^.]*$").expect("constant regex pattern is valid"));
static NAME_CHARS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"[^a-zA-Z0-9 ()\[\]-]").expect("constant regex pattern is valid"));
static SPACES: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\s+").expect("constant regex pattern is valid"));

fn document_name(filename: Option<&str>, names: &mut HashSet<String>) -> String {
    let base = EXT.replace(filename.unwrap_or(""), "").to_string();
    let base = NAME_CHARS.replace_all(&base, " ").to_string();
    let base = SPACES.replace_all(&base, " ").trim().to_string();
    let base: String = base
        .chars()
        .take(200)
        .collect::<String>()
        .trim()
        .to_string();
    let base = if base.is_empty() {
        "document".to_string()
    } else {
        base
    };
    let mut name = base.clone();
    let mut index = 2;
    while names.contains(&name) {
        let suffix = format!(" {index}");
        let prefix: String = base
            .chars()
            .take(200 - suffix.chars().count())
            .collect::<String>()
            .trim_end()
            .to_string();
        name = format!("{prefix}{suffix}");
        index += 1;
    }
    names.insert(name.clone());
    name
}

fn media_base64(part: &MediaPart) -> Result<String, AIError> {
    let inline = shared::require_inline_media(NAME, &part.media)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(inline.base64.trim())
        .map_err(|_| {
            AIError::invalid_request("Bedrock Converse media data must be valid base64")
        })?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn lower_media(part: &MediaPart, names: &mut HashSet<String>) -> Result<Vec<Value>, AIError> {
    let media_type = part.media.media_type();
    let mime = media_type.to_lowercase();
    if let Some(format) = image_format(&mime) {
        return Ok(vec![
            json!({"image": {"format": format, "source": {"bytes": media_base64(part)?}}}),
        ]);
    }
    if mime.starts_with("image/") {
        return Err(AIError::invalid_request(format!(
            "Bedrock Converse does not support image media type {media_type}"
        )));
    }
    if let Some(format) = document_format(&mime) {
        let name = document_name(part.filename.as_deref(), names);
        let block = json!({"document": {"format": format, "name": name, "source": {"bytes": media_base64(part)?}}});
        if let Some(filename) = &part.filename
            && filename != &name
        {
            return Ok(vec![
                json!({"text": format!("Attached file {} has document label {}.", encode(&json!(filename)), encode(&json!(name)))}),
                block,
            ]);
        }
        return Ok(vec![block]);
    }
    Err(AIError::invalid_request(format!(
        "Bedrock Converse does not support media type {media_type}"
    )))
}

fn remove_empty_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(remove_empty_keys).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !k.is_empty())
                .map(|(k, v)| (k.clone(), remove_empty_keys(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Converse rejects replayed names over 64 characters; `flatten_request` already fixed invalid characters.
/// `name.slice(0, 64)` counts UTF-16 code units.
fn tool_name(name: &str) -> String {
    let units: Vec<u16> = name.encode_utf16().take(64).collect();
    String::from_utf16_lossy(&units)
}

fn meta_str(pm: Option<&ProviderMetadata>, key: &str, field: &str) -> Option<String> {
    pm?.get(key)?
        .as_object()?
        .get(field)?
        .as_str()
        .map(String::from)
}

fn append_user(messages: &mut Vec<Value>, content: Vec<Value>) {
    if let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
    {
        last["content"]
            .as_array_mut()
            .expect("user messages are built with a content array")
            .extend(content);
        return;
    }
    messages.push(json!({"role": "user", "content": content}));
}

fn lower_user_content(
    message: &Message,
    cache: &mut CacheBudget,
    names: &mut HashSet<String>,
) -> Result<Vec<Value>, AIError> {
    let mut content = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => content.extend(cache.text(&t.text, t.cache.as_ref())),
            ContentPart::Media(m) => content.extend(lower_media(m, names)?),
            _ => return Err(unsupported_content(NAME, Role::User, &["text", "media"])),
        }
    }
    Ok(content)
}

fn lower_assistant_content(
    message: &Message,
    cache: &mut CacheBudget,
    key: &str,
    normalize: &mut dyn FnMut(&str) -> String,
) -> Result<Vec<Value>, AIError> {
    let mut content = vec![];
    for part in &message.content {
        match part {
            ContentPart::Text(t) => content.extend(cache.text(&t.text, t.cache.as_ref())),
            ContentPart::Reasoning(r) => {
                let signature = r
                    .encrypted
                    .clone()
                    .or_else(|| meta_str(r.provider_metadata.as_ref(), key, "signature"));
                let redacted = meta_str(r.provider_metadata.as_ref(), key, "redactedData");
                if signature.is_none()
                    && let Some(data) = redacted
                {
                    content.push(json!({"reasoningContent": {"redactedContent": data}}));
                    continue;
                }
                match signature.filter(|s| !s.trim().is_empty()) {
                                // Unsigned reasoning cannot be replayed as reasoningContent.
                                None => {}
                                Some(sig) => content.push(json!({"reasoningContent": {"reasoningText": {"text": r.text, "signature": sig}}})),
                            }
            }
            ContentPart::ToolCall(c) => {
                content.push(json!({"toolUse": {"toolUseId": normalize(&c.id), "name": tool_name(&c.name), "input": remove_empty_keys(&c.input)}}));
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
    Ok(content)
}

/// Lower tool results to `toolResult` blocks; images are hoisted into `pending_images` when `hoist` is set.
fn lower_tool_results(
    message: &Message,
    cache: &mut CacheBudget,
    names: &mut HashSet<String>,
    normalize: &mut dyn FnMut(&str) -> String,
    hoist: bool,
    pending_images: &mut Vec<Value>,
) -> Result<Vec<Value>, AIError> {
    let mut content = vec![];
    for part in &message.content {
        let ContentPart::ToolResult(r) = part else {
            return Err(unsupported_content(NAME, Role::Tool, &["tool-result"]));
        };
        let items: Vec<Value> = match &r.result {
            ToolResultValue::Text(_) | ToolResultValue::Error(_) => {
                vec![json!({"text": tool_result_text(&r.result)})]
            }
            ToolResultValue::Json(v) => vec![json!({"json": v})],
            ToolResultValue::Content(items) => {
                let mut out = vec![];
                for item in items {
                    match item {
                        ToolContent::Text { text } => out.push(json!({"text": text})),
                        ToolContent::File { uri, mime, name } => out.extend(lower_media(
                            &tool_file_media(uri, mime, name.as_deref()),
                            names,
                        )?),
                    }
                }
                out
            }
        };
        let status = if matches!(r.result, ToolResultValue::Error(_)) {
            "error"
        } else {
            "success"
        };
        let images: Vec<Value> = if hoist {
            items
                .iter()
                .filter(|i| i.get("image").is_some())
                .cloned()
                .collect()
        } else {
            vec![]
        };
        let result_content = if images.is_empty() {
            items
        } else {
            let non_image: Vec<Value> = items
                .into_iter()
                .filter(|i| i.get("image").is_none())
                .collect();
            if non_image.is_empty() {
                vec![json!({"text": "See attached image."})]
            } else {
                non_image
            }
        };
        content.push(json!({"toolResult": {"toolUseId": normalize(&r.id), "content": result_content, "status": status}}));
        pending_images.extend(images);
        if let Some(b) = cache.block(r.cache.as_ref()) {
            content.push(b);
        }
    }
    Ok(content)
}

pub(super) fn lower_messages(
    request: &LLMRequest,
    cache: &mut CacheBudget,
) -> Result<Vec<Value>, AIError> {
    let mut messages: Vec<Value> = vec![];
    let mut names: HashSet<String> = HashSet::new();
    let mistral = request.model.id.contains("mistral.");
    let mut normalizer = MistralIdNormalizer::new(request);
    let mut normalize = |id: &str| {
        if mistral {
            normalizer.normalize(id)
        } else {
            id.to_string()
        }
    };
    let key = request.metadata_key();
    let hoist = !(request.model.id.contains("anthropic.claude-")
        || request.model.id.contains("amazon.nova-"));
    let mut pending_images: Vec<Value> = vec![];

    for message in &request.messages {
        if message.role != Role::Tool && !pending_images.is_empty() {
            if let Some(last) = messages.last_mut()
                && last.get("role").and_then(Value::as_str) == Some("user")
            {
                last["content"]
                    .as_array_mut()
                    .expect("user messages are built with a content array")
                    .append(&mut pending_images);
            }
            pending_images.clear();
        }
        match message.role {
            Role::System => {
                let part = wrapped_system_update(NAME, message)?;
                let content = cache.text(&part.text, part.cache.as_ref());
                append_user(&mut messages, content);
            }
            Role::User => {
                let content = lower_user_content(message, cache, &mut names)?;
                append_user(&mut messages, content);
            }
            Role::Assistant => {
                let content = lower_assistant_content(message, cache, &key, &mut normalize)?;
                if !content.is_empty() {
                    messages.push(json!({"role": "assistant", "content": content}));
                }
            }
            Role::Tool => {
                let content = lower_tool_results(
                    message,
                    cache,
                    &mut names,
                    &mut normalize,
                    hoist,
                    &mut pending_images,
                )?;
                append_user(&mut messages, content);
            }
        }
    }
    if !pending_images.is_empty()
        && let Some(last) = messages.last_mut()
        && last.get("role").and_then(Value::as_str) == Some("user")
    {
        last["content"]
            .as_array_mut()
            .expect("user messages are built with a content array")
            .append(&mut pending_images);
    }
    Ok(messages)
}

//! Media lowering for Anthropic messages (split from `lower` for size):
//! document/image blocks and tool-result media content.

use base64::Engine;
use serde_json::{Value, json};

use crate::error::AIError;
use crate::json::Object;
use crate::protocols::shared;
use crate::protocols::shared::{tool_file_media, tool_result_text};
use crate::types::{LLMRequest, MediaPart, ToolContent, ToolResultPart, ToolResultValue};

use super::Breakpoints;

use super::super::NAME;
use super::super::invalid;
use super::{cache_control, file_id, transformations};

pub(super) fn document_title(part: &MediaPart) -> Option<String> {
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

pub(super) fn document_context(metadata: Option<&Object>) -> Option<String> {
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

pub(super) fn citations(metadata: Option<&Object>) -> Option<Value> {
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

pub(super) fn image_block(source: Value, cc: Option<Value>, part: &MediaPart) -> Value {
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

pub(super) fn document_block(source: Value, cc: Option<Value>, part: &MediaPart) -> Value {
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

pub(super) fn lower_media(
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

pub(super) fn lower_tool_result_content(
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

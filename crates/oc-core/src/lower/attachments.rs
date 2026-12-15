//! Attachment and tool-call lowering (split from `lower` for size):
//! file attachments to content parts, and tool call/result mapping.

use std::collections::{HashMap, HashSet};

use oc_ai::media::MediaAsset;
use oc_ai::types::{
    ContentPart, MediaPart, TextPart, ToolCallPart, ToolResultPart, ToolResultValue,
};
use serde_json::{Map, Value, json};

use oc_schema::message::{Assistant, AssistantContent, ToolState};
use oc_schema::types::{AttachmentSource, FileAttachment, Metadata};

pub(super) const IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

pub(super) fn b64(data: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

pub(super) fn text_part(
    text: impl Into<String>,
    metadata: Option<Map<String, Value>>,
) -> ContentPart {
    ContentPart::Text(TextPart {
        text: text.into(),
        cache: None,
        metadata,
        provider_metadata: None,
    })
}

pub(super) fn attachment_meta(f: &FileAttachment) -> Map<String, Value> {
    let mut a = Map::new();
    a.insert(
        "source".into(),
        serde_json::to_value(&f.source)
            .expect("serializing a plain derived type to JSON cannot fail"),
    );
    if let Some(n) = &f.name {
        a.insert("name".into(), json!(n));
    }
    if let Some(d) = &f.description {
        a.insert("description".into(), json!(d));
    }
    let mut m = Map::new();
    m.insert("attachment".into(), Value::Object(a));
    m
}

pub(super) fn location(f: &FileAttachment) -> Option<String> {
    let AttachmentSource::Uri { uri } = &f.source else {
        return None;
    };
    let u = url::Url::parse(uri).ok()?;
    if u.scheme() != "file" {
        return None;
    }
    u.to_file_path().ok().map(|p| p.display().to_string())
}

pub(super) fn uri_of(f: &FileAttachment) -> Option<&str> {
    match &f.source {
        AttachmentSource::Uri { uri } => Some(uri),
        _ => None,
    }
}

pub(super) fn attachment_content(f: &FileAttachment) -> Vec<ContentPart> {
    if f.mime == "text/plain" {
        let mut lines = vec![format!(
            "Attached file: {}",
            f.name
                .clone()
                .or_else(|| uri_of(f).map(str::to_string))
                .unwrap_or_else(|| "inline attachment".into())
        )];
        if let Some(d) = &f.description {
            lines.push(format!("Description: {d}"));
        }
        lines.push(String::new());
        lines.push(b64(&f.data));
        return vec![text_part(
            format!("\n\n{}", lines.join("\n")),
            Some(attachment_meta(f)),
        )];
    }
    if f.mime == "application/x-directory" {
        let name = location(f)
            .or_else(|| f.name.clone())
            .or_else(|| uri_of(f).map(str::to_string))
            .unwrap_or_else(|| "directory".into());
        let mut lines = vec![format!("Attached directory: {name}")];
        if let Some(d) = &f.description {
            lines.push(format!("Description: {d}"));
        }
        if !f.data.is_empty() {
            lines.push(String::new());
            lines.push(b64(&f.data));
        }
        return vec![text_part(
            format!("\n\n{}", lines.join("\n")),
            Some(attachment_meta(f)),
        )];
    }
    if is_media_attachment(f) {
        let mut out = Vec::new();
        if let Some(loc) = location(f) {
            out.push(ContentPart::text(format!("Attached file: {loc}")));
        }
        out.push(ContentPart::Media(MediaPart {
            media: Box::new(MediaAsset::base64(f.data.clone(), f.mime.clone())),
            filename: f.name.clone(),
            cache: None,
            metadata: f.description.as_ref().map(|d| {
                let mut m = Map::new();
                m.insert("description".into(), json!(d));
                m
            }),
            provider_metadata: None,
        }));
        return out;
    }
    vec![]
}

/// `isMediaAttachment` (v2.4.6 #68388: audio and video Gemini documents are media too).
pub(super) fn is_media_attachment(f: &FileAttachment) -> bool {
    IMAGE_MIMES.contains(&f.mime.as_str())
        || f.mime == "application/pdf"
        || oc_tools::mime_inline::is_audio_video(&f.mime)
}

pub(super) fn eligible(f: &FileAttachment) -> bool {
    is_media_attachment(f)
        && matches!(f.source, AttachmentSource::Inline)
        && f.mention.as_ref().is_some_and(|m| !m.text.is_empty())
}

pub(super) fn user_attachment_content(files: &[FileAttachment]) -> Vec<ContentPart> {
    if files.iter().filter(|f| eligible(f)).count() < 2 {
        return files.iter().flat_map(attachment_content).collect();
    }
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    files
        .iter()
        .flat_map(|f| {
            if !eligible(f) {
                return attachment_content(f);
            }
            let key = serde_json::to_string(&json!([
                f.mime,
                f.name,
                f.description,
                f.mention
                    .as_ref()
                    .expect("duplicate-detection branch only runs for files with a mention")
                    .text
            ]))
            .expect("serializing a plain derived type to JSON cannot fail");
            let payloads = seen.entry(key).or_default();
            if !payloads.insert(f.data.clone()) {
                return vec![];
            }
            attachment_content(f)
        })
        .collect()
}

pub(super) fn provider_metadata(key: &str, state: Option<&Metadata>) -> Option<Map<String, Value>> {
    state.map(|s| {
        let mut m = Map::new();
        m.insert(key.into(), Value::Object(s.clone()));
        m
    })
}

pub(super) fn tool_input(state: &ToolState) -> Value {
    match state {
        ToolState::Streaming { input } => {
            serde_json::from_str(input).unwrap_or_else(|_| Value::String(input.clone()))
        }
        ToolState::Running { input, .. }
        | ToolState::Completed { input, .. }
        | ToolState::Error { input, .. } => Value::Object(input.clone()),
    }
}

pub(super) struct ToolItem<'a> {
    pub(super) id: &'a str,
    pub(super) name: &'a str,
    pub(super) executed: Option<bool>,
    pub(super) state: &'a ToolState,
}

pub(super) fn tool_call(t: &ToolItem, pm: Option<Map<String, Value>>) -> ContentPart {
    ContentPart::ToolCall(ToolCallPart {
        id: t.id.into(),
        name: t.name.into(),
        namespace: None,
        input: tool_input(t.state),
        provider_executed: t.executed,
        cache: None,
        metadata: None,
        provider_metadata: pm,
    })
}

pub(super) fn tool_result(t: &ToolItem, pm: Option<Map<String, Value>>) -> Option<ToolResultPart> {
    let result = match t.state {
        ToolState::Completed { content, .. } => match content.as_slice() {
            [oc_schema::types::ToolContent::Text { text }] => {
                ToolResultValue::Text(Value::String(text.clone()))
            }
            _ => ToolResultValue::Content(
                serde_json::from_value(serde_json::to_value(content).ok()?).ok()?,
            ),
        },
        ToolState::Error { error, content, .. } => ToolResultValue::Error(json!({
            "error": error,
            "content": content.clone().unwrap_or_default(),
        })),
        _ => return None,
    };
    Some(ToolResultPart {
        id: t.id.into(),
        name: t.name.into(),
        namespace: None,
        result,
        provider_executed: t.executed,
        cache: None,
        metadata: None,
        provider_metadata: pm,
    })
}

/// `ranTool`: a local or hosted call that ran. Sessions migrated from V1 never recorded `time.ran`, so a completed
/// call also counts as run.
pub(super) fn ran_tool(item: &AssistantContent) -> bool {
    matches!(item, AssistantContent::Tool { time, state, .. } if time.ran.is_some() || matches!(&**state, ToolState::Completed { .. }))
}

/// A failed stream is retried from what had already happened: the local calls that ran and everything before
/// them. Cutting after a local call's result keeps the retried request from ending on an assistant reply; hosted
/// calls after it are provider-side reads, so the retry can redo them.
pub(super) fn kept_content(m: &Assistant) -> &[AssistantContent] {
    match &m.error {
        None => &m.content,
        Some(e) if e.kind == "aborted" => &m.content,
        Some(_) => {
            let last = m.content.iter().rposition(|item| {
                matches!(item, AssistantContent::Tool { executed, .. } if *executed != Some(true))
                    && ran_tool(item)
            });
            &m.content[..last.map_or(0, |i| i + 1)]
        }
    }
}

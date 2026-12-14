//! Wire-level context usage processing.

use super::*;

mod attachments;
mod messages;
mod project;

use attachments::{mention_text, stubbed, user_attachment_content, wire_msg, wire_text};
use messages::{estimate_part_wire, part_chars, to_role, wire_messages};
pub(super) use project::project_messages;

pub(super) fn non_neg(v: Option<&Value>) -> i64 {
    match v.and_then(Value::as_f64) {
        Some(f) if f.is_finite() => ((f + 0.5).floor() as i64).max(0),
        _ => 0,
    }
}

pub(super) fn take_utf16(s: &str, max: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in s.chars() {
        let w = ch.len_utf16();
        if units + w > max {
            break;
        }
        out.push(ch);
        units += w;
    }
    out
}

fn snip(s: &str, max: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    take_utf16(&collapsed, max)
}

pub(super) fn safe_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

pub(super) fn str_at(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(super) const IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
pub(super) const AUDIO_VIDEO_MIMES: &[&str] = &[
    "audio/wav",
    "audio/mpeg",
    "audio/aiff",
    "audio/aac",
    "audio/ogg",
    "audio/flac",
    "audio/mp4",
    "video/mp4",
    "video/mpeg",
    "video/quicktime",
    "video/x-msvideo",
    "video/x-flv",
    "video/webm",
    "video/x-ms-wmv",
    "video/3gpp",
];

/// `isMediaMime`: the set `isMediaAttachment` in to-llm-message.ts accepts.
fn is_media_mime(mime: &str) -> bool {
    IMAGE_MIMES.contains(&mime) || mime == "application/pdf" || AUDIO_VIDEO_MIMES.contains(&mime)
}

/// Ceiling division for non-negative counts (`Math.ceil` on the exact quotient).
pub(super) fn ceil_div(a: i64, b: i64) -> i64 {
    if a <= 0 { 0 } else { (a + b - 1) / b }
}

/// `estimateMedia` (`session/compaction.ts`).
pub(super) fn estimate_media(mime: &str, base64_len: i64) -> i64 {
    let t = mime.to_lowercase();
    if t.starts_with("image/") {
        1_500
    } else if t == "application/pdf" {
        2_000
    } else if t.starts_with("video/") {
        1_500.max(ceil_div(base64_len, 500))
    } else if t.starts_with("audio/") {
        ceil_div(base64_len, 650)
    } else {
        0
    }
}

/// `promptTokens` (`session/compaction.ts`).
fn prompt_tokens(tokens: &Value) -> i64 {
    let cache = tokens.get("cache");
    non_neg(tokens.get("input"))
        + non_neg(cache.and_then(|c| c.get("read")))
        + non_neg(cache.and_then(|c| c.get("write")))
}

pub(super) fn to_model_ref(v: &Value) -> Option<ModelRef> {
    let id = v.get("id")?.as_str()?;
    let provider = v.get("providerID")?.as_str()?;
    Some(ModelRef {
        id: id.to_string(),
        provider_id: provider.to_string(),
        variant: v.get("variant").and_then(Value::as_str).map(str::to_string),
    })
}

pub(super) fn same_model(a: &ModelRef, b: &ModelRef) -> bool {
    a.provider_id == b.provider_id && a.id == b.id
}

// ---------------------------------------------------------------------------------------------
// Wire conversion (`session/runner/to-llm-message.ts` on the stored JSON shape)

#[derive(Debug, Clone)]
pub(super) struct RowMsg {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) data: Value,
}

impl RowMsg {
    pub(super) fn field(&self, key: &str) -> &Value {
        self.data.get(key).unwrap_or(&Value::Null)
    }
    fn text(&self) -> String {
        str_at(&self.data, "text")
    }
    pub(super) fn metadata(&self) -> Option<&Value> {
        self.data.get("metadata").filter(|v| v.is_object())
    }
}

// ---------------------------------------------------------------------------------------------
// Projection (`projectMessages`)

#[derive(Debug, Clone, Default)]
pub(super) struct RawDraft {
    pub(super) slot: RawSlot,
    pub(super) wire: String,
    pub(super) role: RawRole,
    pub(super) category: BucketID,
    pub(super) title: String,
    pub(super) chars: i64,
    pub(super) tokens: i64,
    pub(super) r#ref: Option<ItemRef>,
    pub(super) meta: Option<String>,
    pub(super) text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum WireDir {
    In,
    Out,
}

#[derive(Debug, Clone)]
pub(super) struct MediaExtra {
    pub(super) bytes: i64,
    pub(super) dim: Option<MediaDim>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct WireExtra {
    pub(super) gid: Option<String>,
    pub(super) dir: Option<WireDir>,
    pub(super) is_cm: bool,
    pub(super) media: Option<MediaExtra>,
}

#[derive(Debug, Clone)]
pub(super) enum EpochItem {
    Wire {
        part: Box<RawDraft>,
        extra: WireExtra,
    },
    Step {
        seq: i64,
        message_id: String,
        prompt: i64,
        input: i64,
        output: i64,
        reasoning: i64,
        cache_read: i64,
        cache_write: i64,
    },
}

#[derive(Debug, Clone)]
pub(super) struct BlobMeta {
    pub(super) bytes: i64,
    pub(super) width: Option<i64>,
    pub(super) height: Option<i64>,
    pub(super) mime: String,
}

fn msg_ref(
    message_id: &str,
    index: Option<i64>,
    name: Option<String>,
    source: Option<String>,
) -> ItemRef {
    ItemRef::message(message_id, index, name, source)
}

pub(super) fn is_tool_file_ref(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("file")
        && item
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(oc_storage::stored::is_media_ref)
        && item.get("mime").is_some()
}

pub(super) fn ref_hash(uri: &str) -> String {
    uri.strip_prefix("media:").unwrap_or(uri).to_string()
}

pub(super) fn is_native_compaction(data: &Value) -> bool {
    data.get("status").and_then(Value::as_str) == Some("completed")
        && data
            .get("native")
            .and_then(|n| n.get("messages"))
            .is_some_and(|v| !v.is_null())
}

pub(super) trait IfEmpty {
    fn if_empty(self, fallback: String) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, fallback: String) -> String {
        if self.is_empty() { fallback } else { self }
    }
}

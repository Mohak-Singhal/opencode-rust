//! Session context usage (`core/src/session/context-usage.ts`): per-step provider-delta
//! occupancy buckets for a session's active epoch (`get`) and a wire-ordered raw index
//! of the same epoch (`raw`), behind the `experimental.session.contextUsage` /
//! `experimental.session.contextRaw` operations.
//!
//! Messages are projected from the stored JSON rows (parts folded in, media refs kept
//! and described from the blob table, exactly like upstream's
//! `decodeMessageRowsWithRefs`), and the wire shapes mirror
//! `session/runner/to-llm-message.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use oc_schema::types::ModelRef;
use oc_storage::Database;

pub use crate::context_usage_classify::{
    BucketID, GlobalPaths, bucket_for_source, classify_synthetic, classify_tool_call,
    estimate_tokens, is_global_agents_path, js_len, prompt_chars_per_token, route_system_update,
};

#[derive(Debug)]
pub enum Error {
    /// `SessionErrors.NotFoundError`.
    NotFound(String),
    /// `SessionErrors.MessageDecodeError`.
    MessageDecode(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound(id) => write!(f, "Session not found: {id}"),
            Error::MessageDecode(id) => write!(f, "Failed to decode session message {id}"),
            Error::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Other(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------------------------
// Output schema (`schema/src/session-context-usage.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemRefKind {
    System,
    Tools,
    Instruction,
    Message,
    Part,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemRef {
    pub kind: ItemRefKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(rename = "messageID", default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(rename = "partID", default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "toolName", default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl ItemRef {
    fn new(kind: ItemRefKind) -> Self {
        Self {
            kind,
            source: None,
            message_id: None,
            part_id: None,
            index: None,
            name: None,
            tool_name: None,
        }
    }
    fn system(source: &str) -> Self {
        Self {
            source: Some(source.to_string()),
            ..Self::new(ItemRefKind::System)
        }
    }
    fn instruction(source: &str, name: Option<String>) -> Self {
        Self {
            source: Some(source.to_string()),
            name,
            ..Self::new(ItemRefKind::Instruction)
        }
    }
    fn message(
        message_id: &str,
        index: Option<i64>,
        name: Option<String>,
        source: Option<String>,
    ) -> Self {
        Self {
            message_id: Some(message_id.to_string()),
            index,
            name,
            source,
            ..Self::new(ItemRefKind::Message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptPart {
    pub label: String,
    pub source: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSource {
    Live,
    Estimated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub source: PromptSource,
    pub system: Vec<PromptPart>,
    pub tools: Vec<PromptPart>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub measured: i64,
    pub limit: i64,
    #[serde(
        rename = "compactionTrigger",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub compaction_trigger: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve: Option<i64>,
    #[serde(rename = "lastOutput")]
    pub last_output: i64,
    #[serde(rename = "lastReasoning")]
    pub last_reasoning: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheTokens {
    pub input: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cache {
    pub last: CacheTokens,
    pub session: CacheTokens,
    pub misses: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaDim {
    pub width: i64,
    pub height: i64,
    pub mime: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub count: i64,
    pub bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dims: Option<Vec<MediaDim>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketItem {
    pub id: String,
    pub label: String,
    pub tokens: i64,
    pub chars: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub id: BucketID,
    pub tokens: i64,
    pub count: i64,
    pub items: Vec<BucketItem>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub seq: i64,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub prompt: i64,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
    pub delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<BucketID>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub compacted: bool,
    #[serde(rename = "compactionCount")]
    pub compaction_count: i64,
    #[serde(rename = "estimatedTotal")]
    pub estimated_total: i64,
    pub window: Window,
    pub cache: Cache,
    pub media: Media,
    pub prompt: Prompt,
    pub buckets: Vec<Bucket>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSlot {
    System,
    Tools,
    #[default]
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawRole {
    System,
    Tools,
    #[default]
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawPart {
    pub index: i64,
    pub slot: RawSlot,
    pub wire: String,
    pub role: RawRole,
    pub category: BucketID,
    pub title: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(rename = "offsetTokens")]
    pub offset_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub source: PromptSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(rename = "measuredPrompt")]
    pub measured_prompt: i64,
    pub parts: Vec<RawPart>,
}

// ---------------------------------------------------------------------------------------------
// Inputs

#[derive(Debug, Clone)]
pub struct LiveTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The live selection (`SessionContext.select`): the agent, its rendered instructions and
/// tool definitions, as the mounted location would send them.
#[derive(Debug, Clone)]
pub struct LivePrompt {
    pub agent_id: String,
    pub agent_system: Option<String>,
    /// `Instructions.renderInitial` parts `(key, text)`.
    pub rendered: Vec<(String, String)>,
    pub tools: Vec<LiveTool>,
}

/// The catalog facts context usage reads (`Model.Service.get`).
#[derive(Debug, Clone)]
pub struct ModelLite {
    pub name: String,
    pub limit_context: i64,
    pub limit_input: Option<i64>,
}

pub type CatalogLookup<'a> = &'a dyn Fn(&ModelRef) -> Option<ModelLite>;

pub struct Input {
    pub session_id: String,
    pub top_items: Option<i64>,
    pub include_text: bool,
}

pub struct RawInput {
    pub session_id: String,
    pub include_prompt: bool,
}

// ---------------------------------------------------------------------------------------------
// Small helpers (context-usage.ts top-levels)

fn non_neg(v: Option<&Value>) -> i64 {
    match v.and_then(Value::as_f64) {
        Some(f) if f.is_finite() => ((f + 0.5).floor() as i64).max(0),
        _ => 0,
    }
}

fn take_utf16(s: &str, max: usize) -> String {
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

fn safe_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn str_at(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

const IMAGE_MIMES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
const AUDIO_VIDEO_MIMES: &[&str] = &[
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
fn ceil_div(a: i64, b: i64) -> i64 {
    if a <= 0 { 0 } else { (a + b - 1) / b }
}

/// `estimateMedia` (`session/compaction.ts`).
fn estimate_media(mime: &str, base64_len: i64) -> i64 {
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

fn to_model_ref(v: &Value) -> Option<ModelRef> {
    let id = v.get("id")?.as_str()?;
    let provider = v.get("providerID")?.as_str()?;
    Some(ModelRef {
        id: id.to_string(),
        provider_id: provider.to_string(),
        variant: v.get("variant").and_then(Value::as_str).map(str::to_string),
    })
}

fn same_model(a: &ModelRef, b: &ModelRef) -> bool {
    a.provider_id == b.provider_id && a.id == b.id
}

// ---------------------------------------------------------------------------------------------
// Wire conversion (`session/runner/to-llm-message.ts` on the stored JSON shape)

#[derive(Debug, Clone)]
struct RowMsg {
    id: String,
    kind: String,
    data: Value,
}

impl RowMsg {
    fn field(&self, key: &str) -> &Value {
        self.data.get(key).unwrap_or(&Value::Null)
    }
    fn text(&self) -> String {
        str_at(&self.data, "text")
    }
    fn metadata(&self) -> Option<&Value> {
        self.data.get("metadata").filter(|v| v.is_object())
    }
}

/// `stubFile`: a ref file (`uri` present) loses uri/bytes/width/height and carries the uri
/// as its data for media mimes, "" otherwise.
fn stub_file(file: &Value) -> Value {
    if !file.is_object() || file.get("uri").is_none() {
        return file.clone();
    }
    let uri = file
        .get("uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mime = str_at(file, "mime");
    let mut obj = file.as_object().unwrap().clone();
    obj.shift_remove("uri");
    obj.shift_remove("bytes");
    obj.shift_remove("width");
    obj.shift_remove("height");
    obj.insert(
        "data".into(),
        Value::String(if is_media_mime(&mime) {
            uri
        } else {
            String::new()
        }),
    );
    Value::Object(obj)
}

/// `stubMsg`.
fn stubbed(msg: &RowMsg) -> Value {
    if msg.kind != "user" {
        return msg.data.clone();
    }
    let mut data = msg.data.clone();
    if let Some(files) = data.get("files").and_then(Value::as_array) {
        let files: Vec<Value> = files.iter().map(stub_file).collect();
        data["files"] = Value::Array(files);
    }
    data
}

fn file_location(file: &Value) -> Option<String> {
    let source = file.get("source")?;
    if source.get("type").and_then(Value::as_str) != Some("uri") {
        return None;
    }
    let uri = source.get("uri")?.as_str()?;
    let url = url::Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok().map(|p| p.display().to_string())
}

fn b64_decode_text(data: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

fn wire_text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn wire_msg(role: &str, content: Vec<Value>) -> Value {
    json!({"role": role, "content": content})
}

/// `mediaLabel(file, labelAllInline)`.
fn media_label(file: &Value, label_all_inline: bool) -> Option<String> {
    if let Some(location) = file_location(file) {
        return Some(format!("Attached file: {location}"));
    }
    let source = file.get("source");
    if source.and_then(|s| s.get("type")).and_then(Value::as_str) != Some("inline") {
        return None;
    }
    let name = file.get("name").and_then(Value::as_str);
    let mention = file
        .get("mention")
        .and_then(|m| m.get("text"))
        .and_then(Value::as_str);
    let mention_name = mention.filter(|m| m.starts_with('@')).map(|m| &m[1..]);
    if let Some(mention_name) = mention_name {
        if let Some(name) = name {
            let base = std::path::Path::new(name)
                .file_name()
                .and_then(|f| f.to_str());
            if name != mention_name && base != Some(mention_name) {
                return Some(format!("Attached file ({}): {name}", mention.unwrap()));
            }
        }
        return Some(format!("Attached file: {}", name.unwrap_or(mention_name)));
    }
    if label_all_inline {
        if let Some(mention) = mention {
            return Some(match name {
                Some(name) => format!("Attached file ({mention}): {name}"),
                None => format!("Attached file: {mention}"),
            });
        }
        if let Some(name) = name {
            return Some(format!("Attached file: {name}"));
        }
    }
    None
}

/// `attachmentContent(file, labelAllInline)`.
fn attachment_content(file: &Value, label_all_inline: bool) -> Vec<Value> {
    let mime = str_at(file, "mime");
    let data = str_at(file, "data");
    let name = file.get("name").and_then(Value::as_str);
    let description = file.get("description").and_then(Value::as_str);
    if mime == "text/plain" {
        let label = match name {
            Some(n) => n.to_string(),
            None => {
                let source = file.get("source");
                if source.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("uri") {
                    str_at(source.unwrap(), "uri")
                } else {
                    "inline attachment".into()
                }
            }
        };
        let mut lines: Vec<String> = vec![format!("Attached file: {label}")];
        if let Some(d) = description {
            lines.push(format!("Description: {d}"));
        }
        lines.push(String::new());
        lines.push(b64_decode_text(&data));
        return vec![wire_text(&format!("\n\n{}", lines.join("\n")))];
    }
    if mime == "application/x-directory" {
        let label = file_location(file)
            .or_else(|| name.map(str::to_string))
            .unwrap_or_else(|| {
                let source = file.get("source");
                if source.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("uri") {
                    str_at(source.unwrap(), "uri")
                } else {
                    "directory".into()
                }
            });
        let mut lines: Vec<String> = vec![format!("Attached directory: {label}")];
        if let Some(d) = description {
            lines.push(format!("Description: {d}"));
        }
        if !data.is_empty() {
            lines.push(String::new());
            lines.push(b64_decode_text(&data));
        }
        return vec![wire_text(&format!("\n\n{}", lines.join("\n")))];
    }
    if is_media_mime(&mime) {
        let mut out = Vec::new();
        if let Some(label) = media_label(file, label_all_inline) {
            out.push(wire_text(&label));
        }
        let mut part = json!({
            "type": "media",
            "media": {"type": "base64", "data": data, "mediaType": mime},
        });
        if let Some(name) = name {
            part["filename"] = json!(name);
        }
        out.push(part);
        return out;
    }
    Vec::new()
}

fn mention_text(file: &Value) -> Option<&str> {
    file.get("mention")
        .and_then(|m| m.get("text"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
}

/// `userAttachmentContent` over stubbed files.
fn user_attachment_content(files: &[Value]) -> Vec<Value> {
    let inline_at = |f: &Value| {
        is_media_mime(&str_at(f, "mime"))
            && f.get("source")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                == Some("inline")
    };
    let label_all_inline = files
        .iter()
        .any(|f| inline_at(f) && mention_text(f).is_some_and(|t| t.starts_with('@')));
    let eligible = files
        .iter()
        .filter(|f| inline_at(f) && mention_text(f).is_some())
        .count();
    if eligible < 2 {
        return files
            .iter()
            .flat_map(|f| attachment_content(f, label_all_inline))
            .collect();
    }
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    files
        .iter()
        .flat_map(|f| {
            if !(inline_at(f) && mention_text(f).is_some()) {
                return attachment_content(f, label_all_inline);
            }
            let key = serde_json::to_string(&json!([
                str_at(f, "mime"),
                f.get("name").cloned().unwrap_or(Value::Null),
                f.get("description").cloned().unwrap_or(Value::Null),
                mention_text(f).unwrap_or_default(),
            ]))
            .unwrap_or_default();
            let payloads = seen.entry(key).or_default();
            if !payloads.insert(str_at(f, "data")) {
                return Vec::new();
            }
            attachment_content(f, label_all_inline)
        })
        .collect()
}

fn variant_effort(variant: Option<&str>) -> Option<Option<String>> {
    match variant {
        None | Some("default") => Some(None),
        Some(v) if oc_ai::types::REASONING_EFFORTS.contains(&v) => Some(Some(v.to_string())),
        _ => None,
    }
}

fn tool_wire_input(part: &Value) -> Value {
    let state = part.get("state");
    let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
    let input = state
        .and_then(|s| s.get("input"))
        .cloned()
        .unwrap_or(Value::Null);
    if status == Some("streaming")
        && let Some(s) = input.as_str()
        && let Ok(parsed) = serde_json::from_str::<Value>(s)
    {
        return parsed;
    }
    input
}

/// `toolResult` wire shape for a settled tool part; `None` while streaming/running.
fn tool_result_wire(part: &Value) -> Option<Value> {
    let state = part.get("state")?;
    let status = state.get("status")?.as_str()?;
    let id = str_at(part, "id");
    let name = str_at(part, "name");
    match status {
        "completed" => {
            let content = state
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let result = if content.len() == 1 {
                let only = &content[0];
                if only.get("type").and_then(Value::as_str) == Some("text") {
                    json!({"type": "text", "value": str_at(only, "text")})
                } else {
                    json!({"type": "content", "value": content})
                }
            } else {
                json!({"type": "content", "value": content})
            };
            Some(json!({"type": "tool-result", "id": id, "name": name, "result": result}))
        }
        "error" => {
            let result = json!({
                "error": state.get("error").cloned().unwrap_or(Value::Null),
                "content": state.get("content").cloned().unwrap_or(json!([])),
            });
            Some(
                json!({"type": "tool-result", "id": id, "name": name, "result": result, "resultType": "error"}),
            )
        }
        _ => None,
    }
}

fn ran_tool(part: &Value) -> bool {
    part.get("time")
        .and_then(|t| t.get("ran"))
        .is_some_and(|v| !v.is_null())
        || part
            .get("state")
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            == Some("completed")
}

/// `assistant()` from to-llm-message.ts, on the stored JSON shape.
fn assistant_wire(data: &Value, model: &ModelRef) -> Vec<Value> {
    let msg_model = data.get("model").and_then(to_model_ref);
    let same_provider = msg_model
        .as_ref()
        .is_some_and(|m| m.provider_id == model.provider_id);
    let same_model = msg_model.as_ref().is_some_and(|m| same_model(m, model));
    let _ = same_provider;
    let content: Vec<Value> = data
        .get("content")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let error = data.get("error").filter(|v| !v.is_null());
    let aborted = error.is_some_and(|e| e.get("type").and_then(Value::as_str) == Some("aborted"));
    let kept: &[Value] = if error.is_none() || aborted {
        &content
    } else {
        let last = content.iter().rposition(|item| {
            item.get("type").and_then(Value::as_str) == Some("tool")
                && item.get("executed").and_then(Value::as_bool) != Some(true)
                && ran_tool(item)
        });
        &content[..last.map_or(0, |i| i + 1)]
    };
    let cut = error.is_some() || data.get("finish").is_none_or(Value::is_null);
    let items: Vec<(usize, &Value)> = kept
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            !cut || item.get("type").and_then(Value::as_str) != Some("tool")
                || ran_tool(item)
                || item
                    .get("state")
                    .and_then(|s| s.get("error"))
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.starts_with("tool.input"))
        })
        .collect();
    let mut meaningful: Vec<Value> = Vec::new();
    for (position, (_index, item)) in items.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => {
                meaningful.push(json!({"type": "text", "text": str_at(item, "text")}));
            }
            Some("reasoning") => {
                if cut
                    && !items[position + 1..].iter().any(|(_, after)| {
                        after.get("type").and_then(Value::as_str) == Some("tool")
                            || (after.get("type").and_then(Value::as_str) == Some("text")
                                && !str_at(after, "text").trim().is_empty())
                    })
                {
                    continue;
                }
                let text = str_at(item, "text");
                if same_model {
                    let mut part = json!({"type": "reasoning", "text": text});
                    if let Some(native) = item.get("native").filter(|v| !v.is_null()) {
                        part["native"] = native.clone();
                    }
                    meaningful.push(part);
                } else if !text.is_empty() {
                    meaningful.push(json!({"type": "reasoning", "text": text}));
                }
            }
            Some("tool") => {
                meaningful.push(json!({
                    "type": "tool-call",
                    "id": str_at(item, "id"),
                    "name": str_at(item, "name"),
                    "input": tool_wire_input(item),
                }));
                if item.get("executed").and_then(Value::as_bool) == Some(true)
                    && let Some(result) = tool_result_wire(item)
                {
                    meaningful.push(result);
                }
            }
            _ => {}
        }
    }
    let meaningful: Vec<Value> = meaningful
        .into_iter()
        .filter(|p| match p.get("type").and_then(Value::as_str) {
            Some("text") => {
                let t = str_at(p, "text");
                if cut {
                    !t.trim().is_empty()
                } else {
                    !t.is_empty()
                }
            }
            Some("reasoning") => !str_at(p, "text").is_empty() || p.get("native").is_some(),
            _ => true,
        })
        .collect();
    let results: Vec<Value> = items
        .iter()
        .filter_map(|(_, item)| {
            if item.get("type").and_then(Value::as_str) != Some("tool") {
                return None;
            }
            if item.get("executed").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            tool_result_wire(item).map(|r| wire_msg("tool", vec![r]))
        })
        .collect();
    if meaningful.is_empty() {
        return results;
    }
    let mut out = vec![wire_msg("assistant", meaningful)];
    out.extend(results);
    out
}

/// Compaction wire messages, via the typed message and the shared lowering.
fn compaction_wire(msg: &RowMsg, model: &ModelRef) -> Vec<Value> {
    let Ok(typed) = oc_schema::Message::from_row(&msg.id, &msg.kind, &msg.data.to_string()) else {
        return Vec::new();
    };
    crate::lower::to_llm_message(&typed, model, &model.provider_id)
        .iter()
        .map(typed_part_to_wire)
        .collect()
}

fn typed_part_to_wire(m: &oc_ai::types::Message) -> Value {
    let content: Vec<Value> = m.content.iter().map(typed_content_to_wire).collect();
    json!({"role": m.role.as_str(), "content": content})
}

fn typed_content_to_wire(p: &oc_ai::types::ContentPart) -> Value {
    use oc_ai::media::MediaSource;
    use oc_ai::types::{ContentPart, ToolResultValue};
    match p {
        ContentPart::Text(t) => json!({"type": "text", "text": t.text}),
        ContentPart::Reasoning(r) => json!({"type": "reasoning", "text": r.text}),
        ContentPart::Compaction(c) => {
            let mut v = json!({"type": "compaction"});
            if let Some(text) = &c.text {
                v["text"] = json!(text);
            }
            v
        }
        ContentPart::Effort(_) => json!({"type": "effort"}),
        ContentPart::Media(m) => {
            let (data, media_type): (String, String) = match &m.media.source {
                MediaSource::Base64 { data, media_type } => (data.clone(), media_type.clone()),
                MediaSource::Bytes { data, media_type } => {
                    use base64::Engine;
                    (
                        base64::engine::general_purpose::STANDARD.encode(data),
                        media_type.clone(),
                    )
                }
                MediaSource::Url {
                    url, media_type, ..
                } => (url.clone(), media_type.clone().unwrap_or_default()),
                MediaSource::Ref { id, media_type, .. } => {
                    (id.clone(), media_type.clone().unwrap_or_default())
                }
            };
            let mut v = json!({
                "type": "media",
                "media": {"type": "base64", "data": data, "mediaType": media_type},
            });
            if let Some(filename) = &m.filename {
                v["filename"] = json!(filename);
            }
            v
        }
        ContentPart::ToolCall(c) => {
            json!({"type": "tool-call", "id": c.id, "name": c.name, "input": c.input})
        }
        ContentPart::ToolResult(r) => {
            let result = match &r.result {
                ToolResultValue::Content(items) => json!({"type": "content", "value": items}),
                ToolResultValue::Text(v) => json!({"type": "text", "value": v}),
                ToolResultValue::Json(v) => json!({"type": "json", "value": v}),
                ToolResultValue::Error(v) => json!({"error": v}),
            };
            json!({"type": "tool-result", "id": r.id, "name": r.name, "result": result})
        }
    }
}

/// `toLLMMessages([stubMsg(m)], model)` for one stored message.
fn wire_messages(msg: &RowMsg, model: &ModelRef) -> Vec<Value> {
    let data = stubbed(msg);
    match msg.kind.as_str() {
        "agent-switched" | "idle" => Vec::new(),
        "model-switched" => {
            let Some(previous) = data.get("previous").filter(|v| !v.is_null()) else {
                return Vec::new();
            };
            let (Some(to), Some(from)) = (
                data.get("model").and_then(to_model_ref),
                to_model_ref(previous),
            ) else {
                return Vec::new();
            };
            if !same_model(&to, model) || !same_model(&from, model) {
                return Vec::new();
            }
            match (
                variant_effort(to.variant.as_deref()),
                variant_effort(from.variant.as_deref()),
            ) {
                (Some(_), Some(_)) => vec![wire_msg("system", vec![json!({"type": "effort"})])],
                _ => Vec::new(),
            }
        }
        "location-switched" => {
            let directory = data
                .get("location")
                .and_then(|l| l.get("directory"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![wire_msg(
                "user",
                vec![wire_text(&format!(
                    "The working directory has been changed to {directory}."
                ))],
            )]
        }
        "user" => {
            let mut content: Vec<Value> = Vec::new();
            if let Some(skills) = data.get("skills").and_then(Value::as_array) {
                for skill in skills {
                    if let Some(text) = skill
                        .get("text")
                        .filter(|v| !v.is_null())
                        .and_then(Value::as_str)
                    {
                        content.push(wire_text(text));
                    }
                }
            }
            let text = str_at(&data, "text");
            if !text.is_empty() {
                content.push(wire_text(&text));
            }
            if let Some(files) = data.get("files").and_then(Value::as_array) {
                content.extend(user_attachment_content(files));
            }
            if content.is_empty() {
                Vec::new()
            } else {
                vec![wire_msg("user", content)]
            }
        }
        "synthetic" | "skill" => vec![wire_msg("user", vec![wire_text(&str_at(&data, "text"))])],
        "system" => vec![wire_msg("system", vec![wire_text(&str_at(&data, "text"))])],
        "shell" => {
            if msg
                .metadata()
                .and_then(|m| m.get("background"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Vec::new();
            }
            let output = data
                .get("output")
                .and_then(|o| o.get("output"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            vec![wire_msg(
                "user",
                vec![wire_text(&format!(
                    "The following shell command was executed by the user:\n\nCommand:\n{}\n\nOutput:\n{}",
                    str_at(&data, "command"),
                    output
                ))],
            )]
        }
        "assistant" => assistant_wire(&data, model),
        "compaction" => {
            if str_at(&data, "status") != "completed" {
                Vec::new()
            } else {
                compaction_wire(msg, model)
            }
        }
        _ => Vec::new(),
    }
}

/// `partChars` (context-usage.ts).
fn part_chars(p: &Value) -> i64 {
    let kind = p.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" | "reasoning" => js_len(&str_at(p, "text")) as i64,
        "compaction" => p
            .get("text")
            .and_then(Value::as_str)
            .map(|t| js_len(t) as i64)
            .unwrap_or(0),
        "tool-call" => {
            js_len(&str_at(p, "name")) as i64
                + safe_json(p.get("input").unwrap_or(&Value::Null)).len() as i64
        }
        "tool-result" => {
            let result = p.get("result").cloned().unwrap_or(Value::Null);
            if result.get("type").and_then(Value::as_str) == Some("content") {
                result
                    .get("value")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                            .map(|c| js_len(&str_at(c, "text")) as i64)
                            .sum()
                    })
                    .unwrap_or(0)
            } else {
                match result.get("value") {
                    Some(Value::String(s)) => js_len(s) as i64,
                    Some(v) => safe_json(v).len() as i64,
                    None => 0,
                }
            }
        }
        _ => 0,
    }
}

/// `estimatePart` (session/compaction.ts) over a wire part in JSON shape.
fn estimate_part_wire(p: &Value) -> i64 {
    let kind = p.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "compaction" => {
            let text = p.get("text").and_then(Value::as_str).unwrap_or_default();
            estimate_tokens(js_len(text) as i64, 4.0)
        }
        "effort" => 0,
        "text" | "reasoning" => estimate_tokens(js_len(&str_at(p, "text")) as i64, 4.0),
        "media" => {
            let media = p.get("media");
            let mime = media
                .and_then(|m| m.get("mediaType"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let len = media
                .and_then(|m| m.get("data"))
                .and_then(Value::as_str)
                .map(|d| js_len(d) as i64)
                .unwrap_or(0);
            estimate_media(mime, len)
        }
        "tool-call" => estimate_tokens(part_chars(p), 4.0),
        "tool-result" => {
            let result = p.get("result").cloned().unwrap_or(Value::Null);
            if result.get("type").and_then(Value::as_str) == Some("content") {
                result
                    .get("value")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|c| {
                                if c.get("type").and_then(Value::as_str) == Some("text") {
                                    estimate_tokens(js_len(&str_at(c, "text")) as i64, 4.0)
                                } else {
                                    estimate_media(
                                        &str_at(c, "mime"),
                                        js_len(&str_at(c, "uri")) as i64,
                                    )
                                }
                            })
                            .sum()
                    })
                    .unwrap_or(0)
            } else {
                match result.get("value") {
                    Some(Value::String(s)) => estimate_tokens(js_len(s) as i64, 4.0),
                    Some(v) => estimate_tokens(safe_json(v).len() as i64, 4.0),
                    None => 0,
                }
            }
        }
        _ => 0,
    }
}

fn to_role(role: &str) -> RawRole {
    match role {
        "system" => RawRole::System,
        "assistant" => RawRole::Assistant,
        "tool" => RawRole::Tool,
        _ => RawRole::User,
    }
}

// ---------------------------------------------------------------------------------------------
// Projection (`projectMessages`)

#[derive(Debug, Clone, Default)]
struct RawDraft {
    slot: RawSlot,
    wire: String,
    role: RawRole,
    category: BucketID,
    title: String,
    chars: i64,
    tokens: i64,
    r#ref: Option<ItemRef>,
    meta: Option<String>,
    text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum WireDir {
    In,
    Out,
}

#[derive(Debug, Clone)]
struct MediaExtra {
    bytes: i64,
    dim: Option<MediaDim>,
}

#[derive(Debug, Clone, Default)]
struct WireExtra {
    gid: Option<String>,
    dir: Option<WireDir>,
    is_cm: bool,
    media: Option<MediaExtra>,
}

#[derive(Debug, Clone)]
enum EpochItem {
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
struct BlobMeta {
    bytes: i64,
    width: Option<i64>,
    height: Option<i64>,
    mime: String,
}

fn msg_ref(
    message_id: &str,
    index: Option<i64>,
    name: Option<String>,
    source: Option<String>,
) -> ItemRef {
    ItemRef::message(message_id, index, name, source)
}

fn is_tool_file_ref(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("file")
        && item
            .get("uri")
            .and_then(Value::as_str)
            .is_some_and(oc_storage::stored::is_media_ref)
        && item.get("mime").is_some()
}

fn ref_hash(uri: &str) -> String {
    uri.strip_prefix("media:").unwrap_or(uri).to_string()
}

fn is_native_compaction(data: &Value) -> bool {
    data.get("status").and_then(Value::as_str) == Some("completed")
        && data
            .get("native")
            .and_then(|n| n.get("messages"))
            .is_some_and(|v| !v.is_null())
}

trait IfEmpty {
    fn if_empty(self, fallback: String) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, fallback: String) -> String {
        if self.is_empty() { fallback } else { self }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_wire(
    items: &mut Vec<EpochItem>,
    wire: String,
    role: RawRole,
    category: BucketID,
    title: String,
    chars: i64,
    tokens: i64,
    r#ref: ItemRef,
    extra: WireExtra,
) {
    let meta = extra
        .media
        .as_ref()
        .map(|_| ())
        .map(|_| None::<String>)
        .unwrap_or(None);
    let _ = meta;
    items.push(EpochItem::Wire {
        part: Box::new(RawDraft {
            slot: RawSlot::Messages,
            wire,
            role,
            category,
            title,
            chars,
            tokens,
            r#ref: Some(r#ref),
            ..Default::default()
        }),
        extra,
    });
}

fn project_messages(
    entries: &[(i64, RowMsg)],
    target_model: &ModelRef,
    tool_blobs: &HashMap<String, BlobMeta>,
    paths: &GlobalPaths,
) -> Vec<EpochItem> {
    let mut items: Vec<EpochItem> = Vec::new();
    let mut mi: i64 = 0;

    for (seq, m) in entries {
        let seq = *seq;
        if m.kind == "assistant"
            && let Some(tokens) = m.data.get("tokens").filter(|v| !v.is_null())
        {
            let prompt = prompt_tokens(tokens);
            if prompt > 0 {
                let cache = tokens.get("cache").cloned().unwrap_or(Value::Null);
                items.push(EpochItem::Step {
                    seq,
                    message_id: m.id.clone(),
                    prompt,
                    input: non_neg(tokens.get("input")),
                    output: non_neg(tokens.get("output")),
                    reasoning: non_neg(tokens.get("reasoning")),
                    cache_read: non_neg(cache.get("read")),
                    cache_write: non_neg(cache.get("write")),
                });
            }
        }
        let wired = wire_messages(m, target_model);
        if wired.is_empty() {
            continue;
        }
        let content_of = |wm: &Value| -> Vec<Value> {
            wm.get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let role_of = |wm: &Value| -> RawRole {
            to_role(wm.get("role").and_then(Value::as_str).unwrap_or_default())
        };

        match m.kind.as_str() {
            "user" => {
                let wm = &wired[0];
                let content = content_of(wm);
                let skills: Vec<(usize, String, String)> = m
                    .field("skills")
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .enumerate()
                            .filter_map(|(index, s)| {
                                let text = s.get("text").filter(|v| !v.is_null())?.as_str()?;
                                Some((index, str_at(s, "name"), text.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let raw_files: Vec<Value> =
                    m.field("files").as_array().cloned().unwrap_or_default();
                let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
                let mut files: Vec<(Value, i64)> = Vec::new();
                for (index, file) in raw_files.iter().enumerate() {
                    let mime = str_at(file, "mime");
                    if is_media_mime(&mime)
                        && file
                            .get("source")
                            .and_then(|s| s.get("type"))
                            .and_then(Value::as_str)
                            == Some("inline")
                        && let Some(mention) = mention_text(file)
                    {
                        let meta = serde_json::to_string(&json!([
                            mime,
                            file.get("name").cloned().unwrap_or(Value::Null),
                            file.get("description").cloned().unwrap_or(Value::Null),
                            mention,
                        ]))
                        .unwrap_or_default();
                        let payload = file
                            .get("uri")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| str_at(file, "data"));
                        let set = seen.entry(meta).or_default();
                        if set.contains(&payload) {
                            continue;
                        }
                        set.insert(payload);
                    }
                    files.push((file.clone(), index as i64));
                }
                let user_text = m.text();
                let mut fi = 0usize;
                let pick = |files: &[(Value, i64)],
                            fi: &mut usize,
                            pred: &dyn Fn(&Value) -> bool,
                            adv: bool|
                 -> Option<(Value, i64)> {
                    let mut k = *fi;
                    while k < files.len() && !pred(&files[k].0) {
                        k += 1;
                    }
                    let entry = files.get(k).cloned();
                    if adv {
                        *fi = if entry.is_some() { k + 1 } else { k };
                    }
                    entry
                };
                for (pi, p) in content.iter().enumerate() {
                    let ptype = p.get("type").and_then(Value::as_str).unwrap_or_default();
                    let wire = if content.len() > 1 {
                        format!("messages[{mi}].content[{pi}]")
                    } else {
                        format!("messages[{mi}]")
                    };
                    if pi < skills.len() && ptype == "text" {
                        let text = str_at(p, "text");
                        let (index, name, _) = &skills[pi];
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Skills,
                            name.clone(),
                            js_len(&text) as i64,
                            estimate_tokens(js_len(&text) as i64, 4.0),
                            msg_ref(&m.id, Some(*index as i64), Some(name.clone()), None),
                            WireExtra::default(),
                        );
                    } else if !user_text.is_empty() && pi == skills.len() && ptype == "text" {
                        let text = str_at(p, "text");
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Chat,
                            snip(&user_text, 56).if_empty("User message".to_string()),
                            js_len(&text) as i64,
                            estimate_tokens(js_len(&text) as i64, 4.0),
                            msg_ref(&m.id, None, None, None),
                            WireExtra::default(),
                        );
                    } else if ptype == "text" && str_at(p, "text").starts_with("\n\nAttached ") {
                        let text = str_at(p, "text");
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| {
                                let mime = str_at(f, "mime");
                                mime == "text/plain" || mime == "application/x-directory"
                            },
                            true,
                        );
                        let extra_bytes = hit
                            .as_ref()
                            .filter(|(f, _)| f.get("uri").is_some())
                            .map(|(f, _)| f.get("bytes").and_then(Value::as_i64).unwrap_or(0))
                            .unwrap_or(0);
                        let chars = js_len(&text) as i64 + extra_bytes;
                        let title = hit
                            .as_ref()
                            .and_then(|(f, _)| {
                                f.get("name").and_then(Value::as_str).map(str::to_string)
                            })
                            .unwrap_or_else(|| "attachment".into());
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Files,
                            title,
                            chars,
                            estimate_tokens(chars, 4.0),
                            msg_ref(
                                &m.id,
                                hit.as_ref().map(|(_, i)| *i),
                                hit.as_ref().and_then(|(f, _)| {
                                    f.get("name").and_then(Value::as_str).map(str::to_string)
                                }),
                                None,
                            ),
                            WireExtra::default(),
                        );
                    } else if ptype == "text" {
                        let text = str_at(p, "text");
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| is_media_mime(&str_at(f, "mime")),
                            false,
                        );
                        let title = hit
                            .as_ref()
                            .and_then(|(f, _)| {
                                f.get("name").and_then(Value::as_str).map(str::to_string)
                            })
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| {
                                let s = snip(&text, 56);
                                if s.is_empty() { "attachment".into() } else { s }
                            });
                        push_wire(
                            &mut items,
                            wire,
                            RawRole::User,
                            BucketID::Files,
                            title,
                            js_len(&text) as i64,
                            estimate_tokens(js_len(&text) as i64, 4.0),
                            msg_ref(
                                &m.id,
                                hit.as_ref().map(|(_, i)| *i),
                                hit.as_ref().and_then(|(f, _)| {
                                    f.get("name").and_then(Value::as_str).map(str::to_string)
                                }),
                                None,
                            ),
                            WireExtra::default(),
                        );
                    } else if ptype == "media" {
                        let hit = pick(
                            &files,
                            &mut fi,
                            &|f: &Value| is_media_mime(&str_at(f, "mime")),
                            true,
                        );
                        let f = hit.as_ref().map(|(f, _)| f.clone());
                        let mime = f
                            .as_ref()
                            .map(|f| str_at(f, "mime"))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                p.get("media")
                                    .and_then(|md| md.get("mediaType"))
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string()
                            });
                        let is_ref = f.as_ref().is_some_and(|f| f.get("uri").is_some());
                        let bytes = match &f {
                            Some(f) => {
                                if is_ref {
                                    f.get("bytes").and_then(Value::as_i64).unwrap_or(0)
                                } else {
                                    ((js_len(&str_at(f, "data")) as f64 * 0.75) + 0.5).floor()
                                        as i64
                                }
                            }
                            None => 0,
                        };
                        let b64_len = match &f {
                            Some(f) => {
                                if is_ref {
                                    if bytes > 0 {
                                        ceil_div(bytes, 3) * 4
                                    } else {
                                        js_len(&str_at(f, "uri")) as i64
                                    }
                                } else {
                                    js_len(&str_at(f, "data")) as i64
                                }
                            }
                            None => 0,
                        };
                        let dim = if is_ref {
                            let w = f
                                .as_ref()
                                .and_then(|f| f.get("width"))
                                .and_then(Value::as_i64);
                            let h = f
                                .as_ref()
                                .and_then(|f| f.get("height"))
                                .and_then(Value::as_i64);
                            match (w, h) {
                                (Some(w), Some(h)) if w != 0 && h != 0 => Some(MediaDim {
                                    width: w,
                                    height: h,
                                    mime: mime.clone(),
                                }),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let name = f
                            .as_ref()
                            .and_then(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
                            .or_else(|| {
                                p.get("filename")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            });
                        items.push(EpochItem::Wire {
                            part: Box::new(RawDraft {
                                slot: RawSlot::Messages,
                                wire: wire.clone(),
                                role: RawRole::User,
                                category: BucketID::Media,
                                title: name.clone().unwrap_or_else(|| mime.clone()),
                                chars: 0,
                                tokens: estimate_media(&mime, b64_len),
                                r#ref: Some(msg_ref(
                                    &m.id,
                                    hit.as_ref().map(|(_, i)| *i),
                                    name.clone(),
                                    None,
                                )),
                                meta: Some(mime.clone()),
                                ..Default::default()
                            }),
                            extra: WireExtra {
                                media: Some(MediaExtra { bytes, dim }),
                                ..Default::default()
                            },
                        });
                    }
                }
            }
            "synthetic" => {
                let slices = classify_synthetic(&m.data.clone(), paths);
                let multi = slices.len() > 1;
                for (i, s) in slices.iter().enumerate() {
                    push_wire(
                        &mut items,
                        format!("messages[{mi}]"),
                        RawRole::User,
                        s.cat,
                        s.label.clone(),
                        s.chars,
                        s.est,
                        msg_ref(&m.id, multi.then_some(i as i64), None, None),
                        WireExtra::default(),
                    );
                }
            }
            "system" => {
                for s in route_system_update(&m.data) {
                    let d = str_at(&m.data, "description");
                    push_wire(
                        &mut items,
                        format!("messages[{mi}]"),
                        RawRole::System,
                        s.cat,
                        if !d.is_empty() {
                            d
                        } else if !s.source.is_empty() {
                            s.source.clone()
                        } else {
                            "system update".into()
                        },
                        s.chars,
                        s.est,
                        msg_ref(
                            &m.id,
                            None,
                            None,
                            (!s.source.is_empty()).then(|| s.source.clone()),
                        ),
                        WireExtra::default(),
                    );
                }
            }
            "skill" => {
                let text = m.text();
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    RawRole::User,
                    BucketID::Skills,
                    str_at(&m.data, "name"),
                    js_len(&text) as i64,
                    estimate_tokens(js_len(&text) as i64, 4.0),
                    msg_ref(&m.id, None, Some(str_at(&m.data, "name")), None),
                    WireExtra::default(),
                );
            }
            "shell" => {
                let chars: i64 = content_of(&wired[0]).iter().map(part_chars).sum();
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    RawRole::User,
                    BucketID::Shell,
                    snip(&str_at(&m.data, "command"), 48).if_empty("shell".into()),
                    chars,
                    estimate_tokens(chars, 3.5),
                    msg_ref(&m.id, None, None, None),
                    WireExtra::default(),
                );
            }
            "location-switched" | "model-switched" => {
                let chars: i64 = content_of(&wired[0]).iter().map(part_chars).sum();
                let label = if m.kind == "location-switched" {
                    m.data
                        .get("location")
                        .and_then(|l| l.get("directory"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                } else {
                    "Effort change".into()
                };
                push_wire(
                    &mut items,
                    format!("messages[{mi}]"),
                    role_of(&wired[0]),
                    BucketID::Notices,
                    label,
                    chars,
                    estimate_tokens(chars, 4.0),
                    msg_ref(&m.id, None, None, None),
                    WireExtra::default(),
                );
            }
            "compaction" => {
                let nat = is_native_compaction(&m.data);
                for (wi, wm) in wired.iter().enumerate() {
                    let content = content_of(wm);
                    let chars: i64 = content.iter().map(part_chars).sum();
                    let recent_len = m
                        .metadata()
                        .and_then(|md| md.get("recent"))
                        .and_then(Value::as_str)
                        .map(|s| js_len(s) as i64)
                        .unwrap_or(0);
                    let summary_tok = if recent_len > 0 && recent_len < chars {
                        estimate_tokens(chars - recent_len, 4.0) + estimate_tokens(recent_len, 3.1)
                    } else {
                        estimate_tokens(chars, if recent_len > 0 { 3.1 } else { 4.0 })
                    };
                    let tok = if nat {
                        content.iter().map(estimate_part_wire).sum()
                    } else {
                        summary_tok
                    };
                    let mut r#ref = ItemRef::new(ItemRefKind::Compaction);
                    r#ref.message_id = Some(m.id.clone());
                    if wired.len() > 1 {
                        r#ref.index = Some(wi as i64);
                    }
                    push_wire(
                        &mut items,
                        format!("messages[{}]", mi + wi as i64),
                        role_of(wm),
                        BucketID::Compaction,
                        if nat {
                            "Native compaction window".to_string()
                        } else {
                            "Compaction checkpoint".to_string()
                        },
                        chars,
                        tok,
                        r#ref,
                        WireExtra::default(),
                    );
                }
            }
            "assistant" => {
                let stored_content: Vec<Value> =
                    m.field("content").as_array().cloned().unwrap_or_default();
                let tools: HashMap<String, Value> = stored_content
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool"))
                    .map(|t| (str_at(t, "id"), t.clone()))
                    .collect();
                let rsn_parts: usize = wired
                    .iter()
                    .map(|wm| {
                        content_of(wm)
                            .iter()
                            .filter(|p| p.get("type").and_then(Value::as_str) == Some("reasoning"))
                            .count()
                    })
                    .sum();
                let rsn_tok = m
                    .data
                    .get("tokens")
                    .map(|t| non_neg(t.get("reasoning")))
                    .unwrap_or(0);
                let mut rsn_seen: i64 = 0;
                let meta_of = |id: &str| -> Option<Value> {
                    let t = tools.get(id)?;
                    let state = t.get("state")?;
                    match state.get("status").and_then(Value::as_str) {
                        Some("completed") | Some("error") => state.get("metadata").cloned(),
                        _ => None,
                    }
                };
                for (wi, wm) in wired.iter().enumerate() {
                    let content = content_of(wm);
                    let role = role_of(wm);
                    for (pi, p) in content.iter().enumerate() {
                        let ptype = p
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let wire = if content.len() > 1 {
                            format!("messages[{}].content[{}]", mi + wi as i64, pi)
                        } else {
                            format!("messages[{}]", mi + wi as i64)
                        };
                        match ptype.as_str() {
                            "text" => {
                                let text = str_at(p, "text");
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.index = Some(pi as i64);
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    BucketID::Chat,
                                    snip(&text, 56).if_empty("Assistant reply".into()),
                                    js_len(&text) as i64,
                                    estimate_tokens(js_len(&text) as i64, 4.0),
                                    r#ref,
                                    WireExtra::default(),
                                );
                            }
                            "reasoning" => {
                                let text = str_at(p, "text");
                                let tok = if rsn_tok > 0 && rsn_parts > 0 {
                                    let base = rsn_tok / rsn_parts as i64;
                                    let bump = if rsn_seen < rsn_tok % rsn_parts as i64 {
                                        1
                                    } else {
                                        0
                                    };
                                    rsn_seen += 1;
                                    base + bump
                                } else {
                                    estimate_tokens(js_len(&text) as i64, 4.0)
                                };
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.index = Some(pi as i64);
                                r#ref.name = Some("reasoning".into());
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    BucketID::Reasoning,
                                    if text.is_empty() {
                                        "Encrypted thinking".into()
                                    } else {
                                        snip(&text, 56).if_empty("Reasoning".into())
                                    },
                                    js_len(&text) as i64,
                                    tok,
                                    r#ref,
                                    WireExtra::default(),
                                );
                            }
                            "tool-call" => {
                                let name = str_at(p, "name");
                                let id = str_at(p, "id");
                                let cls = classify_tool_call(
                                    &name,
                                    p.get("input"),
                                    meta_of(&id).as_ref(),
                                );
                                let chars = js_len(&name) as i64
                                    + safe_json(p.get("input").unwrap_or(&Value::Null)).len()
                                        as i64;
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.part_id = Some(id.clone());
                                r#ref.tool_name = Some(name.clone());
                                push_wire(
                                    &mut items,
                                    wire,
                                    role,
                                    cls.cat,
                                    cls.label,
                                    chars,
                                    estimate_tokens(chars, 3.5),
                                    r#ref,
                                    WireExtra {
                                        gid: Some(format!("{}:{id}", m.id)),
                                        dir: Some(WireDir::In),
                                        is_cm: cls.is_cm,
                                        media: None,
                                    },
                                );
                            }
                            "tool-result" => {
                                let name = str_at(p, "name");
                                let id = str_at(p, "id");
                                let stored_input = tools
                                    .get(&id)
                                    .and_then(|t| t.get("state"))
                                    .and_then(|s| s.get("input"));
                                let cls =
                                    classify_tool_call(&name, stored_input, meta_of(&id).as_ref());
                                let mut r#ref = ItemRef::new(ItemRefKind::Part);
                                r#ref.message_id = Some(m.id.clone());
                                r#ref.part_id = Some(id.clone());
                                r#ref.tool_name = Some(name.clone());
                                let result = p.get("result").cloned().unwrap_or(Value::Null);
                                let mut text_chars: i64 = 0;
                                if result.get("type").and_then(Value::as_str) == Some("content") {
                                    for (ci, c) in result
                                        .get("value")
                                        .and_then(Value::as_array)
                                        .cloned()
                                        .unwrap_or_default()
                                        .iter()
                                        .enumerate()
                                    {
                                        if c.get("type").and_then(Value::as_str) == Some("text") {
                                            text_chars += js_len(&str_at(c, "text")) as i64;
                                            continue;
                                        }
                                        let uri = str_at(c, "uri");
                                        let blob = if is_tool_file_ref(c) {
                                            tool_blobs.get(&ref_hash(&uri))
                                        } else {
                                            None
                                        };
                                        let comma = if blob.is_none() && uri.starts_with("data:") {
                                            uri.find(',')
                                        } else {
                                            None
                                        };
                                        let b64_len = if let Some(blob) = blob {
                                            if blob.bytes > 0 {
                                                ceil_div(blob.bytes, 3) * 4
                                            } else {
                                                js_len(&uri) as i64
                                            }
                                        } else if let Some(comma) = comma {
                                            js_len(&uri) as i64 - comma as i64 - 1
                                        } else {
                                            js_len(&uri) as i64
                                        };
                                        let bytes = if let Some(blob) = blob {
                                            blob.bytes
                                        } else if comma.is_some() {
                                            ((b64_len as f64 * 0.75) + 0.5).floor() as i64
                                        } else {
                                            0
                                        };
                                        let mime = blob
                                            .map(|b| b.mime.clone())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| str_at(c, "mime"));
                                        let tok = estimate_media(&mime, b64_len);
                                        if tok <= 0 {
                                            continue;
                                        }
                                        let dim = blob.and_then(|b| match (b.width, b.height) {
                                            (Some(w), Some(h)) if w != 0 && h != 0 => {
                                                Some(MediaDim {
                                                    width: w,
                                                    height: h,
                                                    mime: mime.clone(),
                                                })
                                            }
                                            _ => None,
                                        });
                                        let cname = c
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .map(str::to_string);
                                        let mut mref = r#ref.clone();
                                        mref.index = Some(ci as i64);
                                        if cname.is_some() {
                                            mref.name = cname.clone();
                                        }
                                        items.push(EpochItem::Wire {
                                            part: Box::new(RawDraft {
                                                slot: RawSlot::Messages,
                                                wire: wire.clone(),
                                                role,
                                                category: BucketID::Media,
                                                title: cname
                                                    .clone()
                                                    .unwrap_or_else(|| mime.clone()),
                                                chars: 0,
                                                tokens: tok,
                                                r#ref: Some(mref),
                                                meta: Some(mime.clone()),
                                                ..Default::default()
                                            }),
                                            extra: WireExtra {
                                                media: Some(MediaExtra { bytes, dim }),
                                                ..Default::default()
                                            },
                                        });
                                    }
                                } else if let Some(v) = result.get("value") {
                                    text_chars = match v {
                                        Value::String(s) => js_len(s) as i64,
                                        other => safe_json(other).len() as i64,
                                    };
                                }
                                if text_chars > 0 {
                                    push_wire(
                                        &mut items,
                                        wire,
                                        role,
                                        cls.cat,
                                        cls.label,
                                        text_chars,
                                        estimate_tokens(text_chars, 3.5),
                                        r#ref,
                                        WireExtra {
                                            gid: Some(format!("{}:{id}", m.id)),
                                            dir: Some(WireDir::Out),
                                            is_cm: cls.is_cm,
                                            media: None,
                                        },
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        mi += wired.len() as i64;
    }
    items
}

// ---------------------------------------------------------------------------------------------
// Attribution (`attributeEpoch`)

#[derive(Debug, Clone)]
struct Slice {
    wire: String,
    label: String,
    source: String,
    category: BucketID,
    chars: i64,
    tokens: i64,
    text: Option<String>,
    r#ref: ItemRef,
}

#[derive(Debug, Clone)]
struct ResolvedPrompt {
    source: PromptSource,
    system: Vec<Slice>,
    tools: Vec<PromptPart>,
}

#[derive(Debug, Clone)]
struct MutItem {
    id: String,
    label: String,
    tokens: i64,
    chars: i64,
    r#ref: Option<ItemRef>,
    in_tok: i64,
    out_tok: i64,
}

#[derive(Debug, Clone, Default)]
struct MutBucket {
    tokens: i64,
    count: i64,
    in_tok: i64,
    out_tok: i64,
    items: Vec<MutItem>,
}

struct Attribution {
    estimated_total: i64,
    buckets: Vec<Bucket>,
    steps: Vec<Step>,
    media: Media,
    cache: Cache,
}

fn tools_len(tools: &[PromptPart]) -> i64 {
    if tools.is_empty() {
        0
    } else {
        tools.iter().map(|t| t.chars).sum::<i64>() + tools.len() as i64 + 1
    }
}

fn bucket_pos(buckets: &[(BucketID, MutBucket)], id: BucketID) -> Option<usize> {
    buckets.iter().position(|(b, _)| *b == id)
}

fn commit_item(
    buckets: &mut Vec<(BucketID, MutBucket)>,
    merged: &mut HashMap<String, usize>,
    pending: &mut Vec<(BucketID, i64)>,
    top: &mut (i64, String),
    seq_counter: &mut i64,
    ev: &EpochItem,
    tokens: i64,
) {
    if tokens <= 0 {
        return;
    }
    let EpochItem::Wire { part, extra } = ev else {
        return;
    };
    let pos = match bucket_pos(buckets, part.category) {
        Some(pos) => pos,
        None => {
            buckets.push((part.category, MutBucket::default()));
            buckets.len() - 1
        }
    };
    buckets[pos].1.tokens += tokens;
    if extra.is_cm && extra.dir == Some(WireDir::In) {
        buckets[pos].1.in_tok += tokens;
    }
    if extra.is_cm && extra.dir == Some(WireDir::Out) {
        buckets[pos].1.out_tok += tokens;
    }
    let hit = extra.gid.as_ref().and_then(|gid| merged.get(gid).copied());
    match hit {
        Some(item_pos) => {
            let it = &mut buckets[pos].1.items[item_pos];
            it.tokens += tokens;
            it.chars += part.chars;
            if extra.dir == Some(WireDir::In) {
                it.in_tok += tokens;
            }
            if extra.dir == Some(WireDir::Out) {
                it.out_tok += tokens;
            }
        }
        None => {
            *seq_counter += 1;
            let id = extra
                .gid
                .clone()
                .unwrap_or_else(|| format!("item:{seq_counter}"));
            let item_pos = buckets[pos].1.items.len();
            buckets[pos].1.items.push(MutItem {
                id: id.clone(),
                label: part.title.clone(),
                tokens,
                chars: part.chars,
                r#ref: part.r#ref.clone(),
                in_tok: if extra.dir == Some(WireDir::In) {
                    tokens
                } else {
                    0
                },
                out_tok: if extra.dir == Some(WireDir::Out) {
                    tokens
                } else {
                    0
                },
            });
            buckets[pos].1.count += 1;
            if extra.gid.is_some() {
                merged.insert(id, item_pos);
            }
        }
    }
    match pending.iter_mut().find(|(c, _)| *c == part.category) {
        Some((_, v)) => *v += tokens,
        None => pending.push((part.category, tokens)),
    }
    if tokens > top.0 {
        top.0 = tokens;
        top.1 = part.title.clone();
    }
}

fn attribute_epoch(items: &[EpochItem], prompt: &ResolvedPrompt, top_items: i64) -> Attribution {
    let top_items = top_items.max(0) as usize;
    let mut buckets: Vec<(BucketID, MutBucket)> = Vec::new();
    let ensure = |buckets: &mut Vec<(BucketID, MutBucket)>, id: BucketID| -> usize {
        match bucket_pos(buckets, id) {
            Some(pos) => pos,
            None => {
                buckets.push((id, MutBucket::default()));
                buckets.len() - 1
            }
        }
    };
    for (i, s) in prompt.system.iter().enumerate() {
        if s.tokens <= 0 {
            continue;
        }
        let pos = ensure(&mut buckets, s.category);
        let b = &mut buckets[pos].1;
        b.tokens += s.tokens;
        b.count += 1;
        b.items.push(MutItem {
            id: format!("sys:{i}:{}", s.source),
            label: s.label.clone(),
            tokens: s.tokens,
            chars: s.chars,
            r#ref: Some(s.r#ref.clone()),
            in_tok: 0,
            out_tok: 0,
        });
    }
    if !prompt.tools.is_empty() {
        let chars = tools_len(&prompt.tools);
        let tokens = estimate_tokens(chars, 3.5);
        if tokens > 0 {
            let pos = ensure(&mut buckets, BucketID::CmCatalog);
            let b = &mut buckets[pos].1;
            b.tokens += tokens;
            b.count += 1;
            b.items.push(MutItem {
                id: "tools".into(),
                label: format!("Tool definitions ({})", prompt.tools.len()),
                tokens,
                chars,
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
                in_tok: 0,
                out_tok: 0,
            });
        }
    }

    let last_idx = items
        .iter()
        .rposition(|e| matches!(e, EpochItem::Step { .. }));
    let upto = last_idx.map(|i| i + 1).unwrap_or(items.len());
    let mut merged: HashMap<String, usize> = HashMap::new();
    let mut steps: Vec<Step> = Vec::new();
    let mut pending: Vec<(BucketID, i64)> = Vec::new();
    let mut pending_evs: Vec<&EpochItem> = Vec::new();
    let mut dims: Vec<MediaDim> = Vec::new();
    let mut top = (-1i64, String::new());
    let mut prev_prompt: Option<i64> = None;
    let mut last_cache = (0i64, 0i64, 0i64);
    let mut tot_in: i64 = 0;
    let mut tot_cr: i64 = 0;
    let mut tot_cw: i64 = 0;
    let mut misses: i64 = 0;
    let mut media_count: i64 = 0;
    let mut media_bytes: i64 = 0;
    let mut seq_counter: i64 = 0;

    for ev in &items[..upto] {
        match ev {
            EpochItem::Wire { part, extra } => {
                if let Some(media) = &extra.media {
                    media_count += 1;
                    media_bytes += media.bytes;
                    if let Some(dim) = &media.dim {
                        dims.push(dim.clone());
                    }
                }
                if part.tokens > 0 {
                    pending_evs.push(ev);
                }
            }
            EpochItem::Step {
                seq,
                message_id,
                prompt: ev_prompt,
                input,
                output,
                reasoning,
                cache_read,
                cache_write,
            } => {
                let is_first = prev_prompt.is_none();
                let delta = if is_first {
                    *ev_prompt
                } else {
                    ev_prompt - prev_prompt.unwrap()
                };
                if !is_first
                    && delta < 0
                    && let Some((_, rsn)) =
                        buckets.iter_mut().find(|(b, _)| *b == BucketID::Reasoning)
                    && rsn.tokens > 0
                {
                    let keep = (rsn.tokens + delta).max(0);
                    let scale = keep as f64 / rsn.tokens as f64;
                    rsn.tokens = keep;
                    for it in rsn.items.iter_mut() {
                        it.tokens = (it.tokens as f64 * scale + 0.5).floor() as i64;
                    }
                    rsn.items.retain(|it| it.tokens > 0);
                    rsn.count = rsn.items.len() as i64;
                }
                let est_sum: i64 = pending_evs
                    .iter()
                    .map(|e| match e {
                        EpochItem::Wire { part, .. } => part.tokens,
                        _ => 0,
                    })
                    .sum();
                let ratio = if !is_first && delta > 0 && est_sum > 0 {
                    delta as f64 / est_sum as f64
                } else {
                    1.0
                };
                let use_delta =
                    !is_first && delta > 0 && est_sum > 0 && (0.3..=3.0).contains(&ratio);
                let mut rem = delta;
                let count = pending_evs.len();
                for (idx, pe) in pending_evs.iter().enumerate() {
                    let tok = if use_delta {
                        if idx == count - 1 {
                            rem.max(0)
                        } else {
                            match pe {
                                EpochItem::Wire { part, .. } => {
                                    (part.tokens as f64 * ratio + 0.5).floor() as i64
                                }
                                _ => 0,
                            }
                        }
                    } else {
                        match pe {
                            EpochItem::Wire { part, .. } => part.tokens,
                            _ => 0,
                        }
                    };
                    rem -= tok;
                    commit_item(
                        &mut buckets,
                        &mut merged,
                        &mut pending,
                        &mut top,
                        &mut seq_counter,
                        pe,
                        tok,
                    );
                }
                let mut primary: Option<BucketID> = None;
                let mut best: i64 = -1;
                for (cat, tok) in &pending {
                    if *tok > best {
                        primary = Some(*cat);
                        best = *tok;
                    }
                }
                if primary.is_none() && is_first && !prompt.system.is_empty() {
                    primary = Some(BucketID::Baseline);
                }
                let label = take_utf16(
                    &top.1.if_empty(if is_first {
                        "initial request".into()
                    } else {
                        "continuation".into()
                    }),
                    64,
                );
                steps.push(Step {
                    seq: *seq,
                    message_id: message_id.clone(),
                    prompt: *ev_prompt,
                    input: *input,
                    output: *output,
                    reasoning: *reasoning,
                    cache_read: *cache_read,
                    cache_write: *cache_write,
                    delta,
                    primary,
                    label,
                });
                tot_in += input;
                tot_cr += cache_read;
                tot_cw += cache_write;
                if steps.len() > 1
                    && *ev_prompt > 0
                    && (*cache_read as f64) / (*ev_prompt as f64) < 0.5
                {
                    misses += 1;
                }
                prev_prompt = Some(*ev_prompt);
                last_cache = (*input, *cache_read, *cache_write);
                pending.clear();
                pending_evs = Vec::new();
                top = (-1, String::new());
            }
        }
    }
    if last_idx.is_none() {
        let evs: Vec<&EpochItem> = pending_evs.clone();
        for pe in evs {
            let tok = match pe {
                EpochItem::Wire { part, .. } => part.tokens,
                _ => 0,
            };
            commit_item(
                &mut buckets,
                &mut merged,
                &mut pending,
                &mut top,
                &mut seq_counter,
                pe,
                tok,
            );
        }
    }

    let mut built: Vec<Bucket> = buckets
        .into_iter()
        .filter(|(_, b)| b.tokens > 0)
        .map(|(id, b)| {
            let mut items: Vec<BucketItem> = b
                .items
                .iter()
                .map(|it| BucketItem {
                    id: it.id.clone(),
                    label: it.label.clone(),
                    tokens: it.tokens,
                    chars: it.chars,
                    r#ref: it.r#ref.clone(),
                    in_tok: (id == BucketID::Codemode && it.in_tok > 0).then_some(it.in_tok),
                    out_tok: (id == BucketID::Codemode && it.out_tok > 0).then_some(it.out_tok),
                })
                .collect();
            items.sort_by_key(|i| std::cmp::Reverse(i.tokens));
            items.truncate(top_items);
            Bucket {
                id,
                tokens: b.tokens,
                count: b.count,
                items,
                in_tok: (id == BucketID::Codemode && b.in_tok > 0).then_some(b.in_tok),
                out_tok: (id == BucketID::Codemode && b.out_tok > 0).then_some(b.out_tok),
            }
        })
        .collect();
    built.sort_by_key(|b| std::cmp::Reverse(b.tokens));

    let steps = if steps.len() > 200 {
        steps.split_off(steps.len() - 200)
    } else {
        steps
    };
    Attribution {
        estimated_total: built.iter().map(|b| b.tokens).sum(),
        buckets: built,
        steps,
        media: Media {
            count: media_count,
            bytes: media_bytes,
            dims: (!dims.is_empty()).then_some(dims),
        },
        cache: Cache {
            last: CacheTokens {
                input: last_cache.0,
                cache_read: last_cache.1,
                cache_write: last_cache.2,
            },
            session: CacheTokens {
                input: tot_in,
                cache_read: tot_cr,
                cache_write: tot_cw,
            },
            misses,
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Prompt resolution (`resolvePrompt`)

fn optimize_base(model: &ModelRef, model_name: &str, tools: &[String]) -> String {
    let identity = crate::prompt::ModelIdentity {
        id: &model.id,
        name: model_name,
        provider_id: &model.provider_id,
    };
    let tool_refs: Vec<&str> = tools.iter().map(String::as_str).collect();
    crate::prompt::system_parts(None, &tool_refs, &identity, "")
        .first()
        .cloned()
        .unwrap_or_default()
}

fn identity_text(model_name: &str, model: &ModelRef) -> String {
    format!(
        "# Your Model\n- Name: {model_name}\n- Provider ID: {}\n- Model ID: {}",
        model.provider_id, model.id
    )
}

fn split_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("\n\nInstructions from: ") {
        let cut = at + 2;
        blocks.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    blocks.push(rest);
    blocks
}

fn is_file_entry(v: &Value) -> bool {
    v.is_object()
        && v.get("path").is_some_and(Value::is_string)
        && v.get("content").is_some_and(Value::is_string)
}

fn resolve_prompt(
    model: Option<&ModelRef>,
    catalog: Option<CatalogLookup>,
    raw_values: &std::collections::BTreeMap<String, Value>,
    keep: bool,
    paths: &GlobalPaths,
    live: Option<&LivePrompt>,
) -> ResolvedPrompt {
    let model_name: Option<String> = model.map(|m| {
        catalog
            .and_then(|c| c(m))
            .map(|lite| lite.name)
            .unwrap_or_else(|| m.id.clone())
    });
    let agent_system = live
        .and_then(|l| l.agent_system.clone())
        .filter(|s| !s.is_empty());
    let tool_names: Vec<String> = match live {
        Some(l) => l.tools.iter().map(|t| t.name.clone()).collect(),
        None => {
            if raw_values.contains_key("core/codemode") {
                vec!["execute".into()]
            } else {
                Vec::new()
            }
        }
    };
    let tool_refs: Vec<&str> = tool_names.iter().map(String::as_str).collect();
    let raw_base = agent_system
        .clone()
        .unwrap_or_else(|| crate::prompt::render(crate::prompt::SYSTEM, &tool_refs));
    let base_text = if agent_system.is_some() {
        raw_base.clone()
    } else if let Some(model) = &model {
        optimize_base(
            model,
            model_name.as_deref().unwrap_or(model.id.as_str()),
            &tool_names,
        )
    } else {
        raw_base.clone()
    };
    let base_src = if agent_system.is_some() {
        format!(
            "agent/{}",
            live.map(|l| l.agent_id.as_str()).unwrap_or_default()
        )
    } else if base_text != raw_base {
        "core/system-model".into()
    } else {
        "core/system".into()
    };

    let mut system: Vec<Slice> = Vec::new();
    let add = |system: &mut Vec<Slice>,
               wire: String,
               source: &str,
               label: String,
               category: BucketID,
               text: &str,
               r#ref: ItemRef| {
        let tokens = estimate_tokens(js_len(text) as i64, prompt_chars_per_token(source));
        system.push(Slice {
            wire,
            source: source.to_string(),
            label,
            category,
            chars: js_len(text) as i64,
            tokens,
            text: keep.then(|| text.to_string()),
            r#ref,
        });
    };
    if !base_text.is_empty() {
        let label = if agent_system.is_some() {
            format!(
                "Agent prompt: {}",
                live.map(|l| l.agent_id.as_str()).unwrap_or_default()
            )
        } else if base_text != raw_base && model.is_some() {
            format!("Model system prompt ({})", model.unwrap().id)
        } else {
            "Base harness prompt".into()
        };
        add(
            &mut system,
            "system[0]".into(),
            &base_src,
            label,
            BucketID::Baseline,
            &base_text,
            ItemRef::system(&base_src),
        );
    }
    if let (Some(model), Some(name)) = (model, &model_name) {
        let id_text = identity_text(name, model);
        let wire = format!("system[{}]", system.len());
        add(
            &mut system,
            wire,
            "plugin/identity",
            "Model identity".into(),
            BucketID::Baseline,
            &id_text,
            ItemRef::system("plugin/identity"),
        );
    }

    let slot = system.len();
    let push_instr = |system: &mut Vec<Slice>, key: &str, text: &str| {
        if text.is_empty() {
            return;
        }
        let wire = format!("system[{slot}] · {key}");
        if key == "core/instructions" || key == "core/cwd-instructions" {
            for block in split_blocks(text) {
                if block.is_empty() {
                    continue;
                }
                let line = block.lines().next().unwrap_or_default();
                let file = line
                    .strip_prefix("Instructions from: ")
                    .map(|f| f.trim().to_string())
                    .unwrap_or_default();
                let cat = if !file.is_empty() && is_global_agents_path(&file, paths) {
                    BucketID::AgentsGlobal
                } else {
                    BucketID::AgentsLocal
                };
                add(
                    system,
                    wire.clone(),
                    key,
                    if file.is_empty() {
                        key.into()
                    } else {
                        file.clone()
                    },
                    cat,
                    block,
                    ItemRef::instruction(key, (!file.is_empty()).then_some(file)),
                );
            }
            return;
        }
        let (label, name) = if let Some(rest) = key.strip_prefix("api/") {
            (rest.to_string(), Some(rest.to_string()))
        } else {
            (key.strip_prefix("core/").unwrap_or(key).to_string(), None)
        };
        add(
            system,
            wire,
            key,
            label,
            bucket_for_source(key),
            text,
            ItemRef::instruction(key, name),
        );
    };

    match live {
        Some(l) => {
            for (key, text) in &l.rendered {
                push_instr(&mut system, key, text);
            }
        }
        None => {
            for (key, val) in raw_values {
                if key == "core/codemode"
                    && let Ok(summary) =
                        serde_json::from_value::<oc_codemode::catalog::Summary>(val.clone())
                {
                    let rendered = oc_codemode::catalog::render(&summary);
                    push_instr(&mut system, key, &rendered);
                    continue;
                }
                if key == "core/instructions" || key == "core/cwd-instructions" {
                    let files: Vec<&Value> = match val {
                        Value::Array(a) => a.iter().filter(|v| is_file_entry(v)).collect(),
                        v if is_file_entry(v) => vec![v],
                        _ => Vec::new(),
                    };
                    if !files.is_empty() {
                        let text = files
                            .iter()
                            .map(|f| {
                                format!(
                                    "Instructions from: {}\n{}",
                                    str_at(f, "path"),
                                    str_at(f, "content")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        push_instr(&mut system, key, &text);
                        continue;
                    }
                }
                let text = match val {
                    Value::String(s) => s.clone(),
                    other => safe_json(other),
                };
                push_instr(&mut system, key, &text);
            }
        }
    }

    let tools: Vec<PromptPart> = match live {
        Some(l) => l
            .tools
            .iter()
            .filter_map(|t| {
                let text = format!(
                    "{{\"name\":{},\"description\":{},\"inputSchema\":{}}}",
                    safe_json(&json!(t.name)),
                    safe_json(&json!(t.description)),
                    safe_json(&t.input_schema),
                );
                if text.is_empty() {
                    return None;
                }
                Some(PromptPart {
                    label: t.name.clone(),
                    source: format!("tool/{}", t.name),
                    chars: js_len(&text) as i64,
                    tokens: estimate_tokens(js_len(&text) as i64, 3.5),
                    text: keep.then_some(text),
                })
            })
            .collect(),
        None => Vec::new(),
    };
    ResolvedPrompt {
        source: if live.is_some() {
            PromptSource::Live
        } else {
            PromptSource::Estimated
        },
        system,
        tools,
    }
}

/// `resolveWindowLimits`.
fn resolve_window_limits(
    model: Option<&ModelRef>,
    catalog: Option<CatalogLookup>,
    buffer: Option<&oc_config::schema::CompactionBuffer>,
) -> (i64, Option<i64>, Option<i64>) {
    let Some(model) = model else {
        return (0, None, None);
    };
    let Some(lite) = catalog.and_then(|c| c(model)) else {
        return (0, None, None);
    };
    let limit = input_window(lite.limit_context, lite.limit_input);
    if limit <= 0 {
        return (0, None, None);
    }
    let Some(ceiling) =
        crate::compaction::calculate_ceiling(lite.limit_context, lite.limit_input, buffer)
    else {
        return (limit, None, None);
    };
    let trigger = ceiling.clamp(0, limit);
    (limit, Some(trigger), Some(limit - trigger))
}

fn input_window(context: i64, input: Option<i64>) -> i64 {
    match input {
        Some(i) if i != 0 && context != 0 => i.min(context),
        Some(i) if i != 0 => i,
        _ => context,
    }
    .max(0)
}

// ---------------------------------------------------------------------------------------------
// Loading (`loadAndPrepare`)

struct Prepared {
    session_id: String,
    through_seq: i64,
    compaction_count: i64,
    model: Option<ModelRef>,
    prompt: ResolvedPrompt,
    items: Vec<EpochItem>,
    measured_prompt: i64,
}

fn decode_rows(
    db: &Database,
    rows: &mut Vec<(i64, String, String, String)>,
) -> Result<Vec<(i64, RowMsg)>> {
    let meta: HashMap<String, oc_storage::stored::Meta> =
        db.with(|c| oc_storage::stored::keep_refs(c, rows))?;
    let mut out = Vec::new();
    for (seq, id, kind, data) in rows.drain(..) {
        let mut value: Value =
            serde_json::from_str(&data).map_err(|_| Error::MessageDecode(id.clone()))?;
        if kind == "user"
            && let Some(files) = value.get_mut("files").and_then(Value::as_array_mut)
        {
            oc_storage::stored::describe(files, &meta);
        }
        out.push((
            seq,
            RowMsg {
                id,
                kind,
                data: value,
            },
        ));
    }
    Ok(out)
}

fn fetch_rows(
    db: &Database,
    session_id: &str,
    from: Option<i64>,
    to: Option<i64>,
) -> Result<Vec<(i64, RowMsg)>> {
    let mut rows: Vec<(i64, String, String, String)> = db.with(|c| {
        let mut s = c.prepare(
            "SELECT seq, id, type, data FROM session_message WHERE session_id = ?1 \
             AND (?2 IS NULL OR seq >= ?2) AND (?3 IS NULL OR seq <= ?3) ORDER BY seq ASC",
        )?;
        s.query_map(rusqlite::params![session_id, from, to], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
    })?;
    decode_rows(db, &mut rows)
}

fn load_instruction_blobs(
    db: &Database,
    initial: Option<&Value>,
) -> std::collections::BTreeMap<String, Value> {
    let mut out = std::collections::BTreeMap::new();
    let Some(Value::Object(entries)) = initial else {
        return out;
    };
    for (key, hash) in entries {
        let Some(hash) = hash.as_str() else { continue };
        let value: Option<Option<String>> = db
            .with(|c| {
                c.query_row(
                    "SELECT value FROM instruction_blob WHERE hash = ?",
                    [hash],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap_or(None);
        if let Some(Some(text)) = value
            && let Ok(v) = serde_json::from_str::<Value>(&text)
        {
            out.insert(key.clone(), v);
        }
    }
    out
}

fn load_tool_blob_meta(db: &Database, msgs: &[RowMsg]) -> HashMap<String, BlobMeta> {
    let mut hashes: HashSet<String> = HashSet::new();
    for m in msgs {
        if m.kind != "assistant" {
            continue;
        }
        let Some(content) = m.field("content").as_array() else {
            continue;
        };
        for p in content {
            if p.get("type").and_then(Value::as_str) != Some("tool") {
                continue;
            }
            let state = p.get("state");
            let status = state.and_then(|s| s.get("status")).and_then(Value::as_str);
            if !matches!(status, Some("completed") | Some("error")) {
                continue;
            }
            if let Some(items) = state
                .and_then(|s| s.get("content"))
                .and_then(Value::as_array)
            {
                for c in items.iter().filter(|c| is_tool_file_ref(c)) {
                    hashes.insert(ref_hash(&str_at(c, "uri")));
                }
            }
        }
    }
    let mut meta: HashMap<String, BlobMeta> = HashMap::new();
    if hashes.is_empty() {
        return meta;
    }
    let list: Vec<&String> = hashes.iter().collect();
    for chunk in list.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        type BlobMetaRow = (String, i64, Option<i64>, Option<i64>, String);
        let rows: Vec<BlobMetaRow> = db
            .with(|c| {
                let mut s = c.prepare(&format!(
                    "SELECT hash, bytes, width, height, mime FROM blob WHERE hash IN ({placeholders})"
                ))?;
                s.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (hash, bytes, width, height, mime) in rows {
            meta.insert(
                hash,
                BlobMeta {
                    bytes,
                    width,
                    height,
                    mime,
                },
            );
        }
    }
    meta
}

fn hydrate_recent_text(
    db: &Database,
    session_id: &str,
    first_seq: i64,
    first: &mut RowMsg,
) -> Result<()> {
    let keep_id = first
        .metadata()
        .and_then(|m| m.get("keepID"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if !keep_id.starts_with("msg_") {
        return Ok(());
    }
    let start: Option<i64> = db.with(|c| {
        c.query_row(
            "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
            [session_id, keep_id.as_str()],
            |r| r.get::<_, i64>(0),
        )
        .optional()
    })?;
    let Some(start) = start else {
        return Ok(());
    };
    let rows = fetch_rows(db, session_id, Some(start), Some(first_seq - 1))?;
    let recent = rows
        .iter()
        .filter(|(seq, _)| *seq < first_seq)
        .map(|(_, m)| {
            oc_schema::Message::from_row(&m.id, &m.kind, &m.data.to_string())
                .map(|typed| crate::recent_text::message_to_text(&typed))
                .unwrap_or_default()
        })
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(obj) = first.data.as_object_mut() {
        let entry = obj
            .entry("metadata".to_string())
            .or_insert_with(|| json!({}));
        if let Some(md) = entry.as_object_mut() {
            md.insert("recent".into(), Value::String(recent));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn load_and_prepare(
    db: &Database,
    paths: &GlobalPaths,
    session_id: &str,
    include_text: bool,
    live: Option<&LivePrompt>,
    catalog: Option<CatalogLookup>,
) -> Result<Prepared> {
    struct Header {
        model: Option<ModelRef>,
        epoch_start: Option<i64>,
        initial_values: Option<Value>,
    }
    let header: Option<Header> = db.with(|c| {
        c.query_row(
            "SELECT session.model, state.epoch_start, state.initial_values \
             FROM session_v2 AS session \
             LEFT JOIN instruction_state AS state ON state.session_id = session.id \
             WHERE session.id = ?",
            [session_id],
            |r| {
                let model_text: Option<String> = r.get(0)?;
                let initial_text: Option<String> = r.get(2)?;
                Ok(Header {
                    model: model_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok())
                        .and_then(|v| to_model_ref(&v)),
                    epoch_start: r.get(1)?,
                    initial_values: initial_text
                        .as_deref()
                        .and_then(|t| serde_json::from_str::<Value>(t).ok()),
                })
            },
        )
        .optional()
    })?;
    let Some(header) = header else {
        return Err(Error::NotFound(session_id.to_string()));
    };

    let max_seq: Option<i64> = db.with(|c| {
        c.query_row(
            "SELECT max(seq) FROM session_message WHERE session_id = ?",
            [session_id],
            |r| r.get::<_, Option<i64>>(0),
        )
    })?;
    type CompactionRows = (Option<String>, Vec<(i64, Option<String>, bool)>);
    let (last_model_row, comp_rows): CompactionRows = match max_seq {
        None => (None, Vec::new()),
        Some(hi) => {
            let last: Option<String> = db
                .with(|c| {
                    c.query_row(
                        "SELECT json_extract(data, '$.model') FROM session_message \
                         WHERE session_id = ? AND seq <= ? AND type = 'assistant' \
                         ORDER BY seq DESC LIMIT 1",
                        rusqlite::params![session_id, hi],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                })?
                .flatten();
            let comps: Vec<(i64, Option<String>, bool)> = db.with(|c| {
                    let mut s = c.prepare(
                        "SELECT seq, json_extract(data, '$.model'), \
                         coalesce(json_extract(data, '$.native.messages'), json_extract(data, '$.providerContext')) IS NOT NULL \
                         FROM session_message WHERE session_id = ? AND seq <= ? AND type = 'compaction' \
                         AND json_extract(data, '$.status') = 'completed' ORDER BY seq DESC",
                    )?;
                    s.query_map(rusqlite::params![session_id, hi], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
                })?;
            (last, comps)
        }
    };
    let decode_model_json = |text: &Option<String>| -> Option<ModelRef> {
        text.as_deref()
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .and_then(|v| to_model_ref(&v))
    };
    let model = decode_model_json(&last_model_row).or(header.model.clone());
    let same = |m: Option<&ModelRef>| -> bool {
        match &model {
            None => true,
            Some(model) => m.is_some_and(|m| same_model(m, model)),
        }
    };
    let can_replay = |m: &RowMsg| -> bool {
        !(m.kind == "compaction" && is_native_compaction(&m.data))
            || (same(m.data.get("model").and_then(to_model_ref).as_ref())
                && native_window_decodes(&m.data))
    };

    let mut bounds: Vec<Option<i64>> = comp_rows
        .iter()
        .filter(|(_, model_text, is_native)| {
            !*is_native || same(decode_model_json(model_text).as_ref())
        })
        .map(|(seq, _, _)| Some(*seq))
        .collect();
    bounds.push(None);

    let mut active: Vec<(i64, RowMsg)> = Vec::new();
    if let Some(hi) = max_seq {
        for bound in &bounds {
            let rows = fetch_rows(db, session_id, *bound, Some(hi))?;
            if bound.is_some() {
                match rows.first() {
                    Some((_, first)) if can_replay(first) => {}
                    _ => continue,
                }
            }
            active = rows;
            break;
        }
    }
    if let Some((first_seq, first_msg)) = active.first_mut()
        && first_msg.kind == "compaction"
        && str_at(&first_msg.data, "status") == "completed"
    {
        let seq = *first_seq;
        hydrate_recent_text(db, session_id, seq, first_msg)?;
    }

    let native_seq = active
        .iter()
        .rev()
        .find(|(_, m)| is_native_compaction(&m.data))
        .map(|(seq, _)| *seq);
    let epoch_start = header.epoch_start.unwrap_or(i64::MAX);
    let visible: Vec<(i64, RowMsg)> = active
        .into_iter()
        .filter(|(seq, m)| {
            !(m.kind == "system" && native_seq.is_some_and(|n| *seq < n))
                && !(m.kind == "system"
                    && m.metadata()
                        .and_then(|md| md.get("notice"))
                        .and_then(Value::as_str)
                        == Some("instructions")
                    && *seq < epoch_start)
                && can_replay(m)
        })
        .collect();

    let raw_values = load_instruction_blobs(db, header.initial_values.as_ref());
    let visible_msgs: Vec<RowMsg> = visible.iter().map(|(_, m)| m.clone()).collect();
    let tool_blobs = load_tool_blob_meta(db, &visible_msgs);
    let prompt = resolve_prompt(
        model.as_ref(),
        catalog,
        &raw_values,
        include_text,
        paths,
        live,
    );
    let items = project_messages(
        &visible,
        model.as_ref().unwrap_or(&fallback_model()),
        &tool_blobs,
        paths,
    );
    let measured_prompt = items.iter().rev().find_map(|e| match e {
        EpochItem::Step { prompt, .. } => Some(*prompt),
        _ => None,
    });
    Ok(Prepared {
        session_id: session_id.to_string(),
        through_seq: non_neg(max_seq.map(|s| json!(s)).as_ref()),
        compaction_count: comp_rows.len() as i64,
        model,
        prompt,
        items,
        measured_prompt: measured_prompt.unwrap_or(0),
    })
}

fn fallback_model() -> ModelRef {
    ModelRef {
        id: "unknown".into(),
        provider_id: "unknown".into(),
        variant: None,
    }
}

fn native_window_decodes(data: &Value) -> bool {
    data.get("native")
        .and_then(|n| n.get("messages"))
        .is_some_and(|v| crate::history::decode_window(v).is_some())
        || data
            .get("providerContext")
            .is_some_and(|v| crate::history::decode_window(v).is_some())
}

// ---------------------------------------------------------------------------------------------
// Public entry points

pub fn get(
    db: &Database,
    paths: &GlobalPaths,
    input: Input,
    live: Option<LivePrompt>,
    catalog: Option<CatalogLookup>,
    buffer: Option<&oc_config::schema::CompactionBuffer>,
) -> Result<Info> {
    let p = load_and_prepare(
        db,
        paths,
        &input.session_id,
        input.include_text,
        live.as_ref(),
        catalog,
    )?;
    let (limit, trigger, reserve) = resolve_window_limits(p.model.as_ref(), catalog, buffer);
    let attr = attribute_epoch(&p.items, &p.prompt, input.top_items.unwrap_or(12));
    let last_step = items_last_step(&p.items);
    let system: Vec<PromptPart> = p
        .prompt
        .system
        .iter()
        .map(|s| PromptPart {
            label: s.label.clone(),
            source: s.source.clone(),
            chars: s.chars,
            tokens: s.tokens,
            text: s.text.clone(),
        })
        .collect();
    Ok(Info {
        session_id: p.session_id.clone(),
        through_seq: p.through_seq,
        compacted: p.compaction_count > 0,
        compaction_count: p.compaction_count,
        estimated_total: attr.estimated_total,
        window: Window {
            measured: last_step.map(|s| s.0).unwrap_or(0),
            limit,
            compaction_trigger: trigger,
            reserve,
            last_output: last_step.map(|s| s.1).unwrap_or(0),
            last_reasoning: last_step.map(|s| s.2).unwrap_or(0),
            model: p.model.clone(),
        },
        cache: attr.cache,
        media: attr.media,
        prompt: Prompt {
            source: p.prompt.source,
            system,
            tools: p.prompt.tools.clone(),
        },
        buckets: attr.buckets,
        steps: attr.steps,
    })
}

fn items_last_step(items: &[EpochItem]) -> Option<(i64, i64, i64)> {
    items.iter().rev().find_map(|e| match e {
        EpochItem::Step {
            prompt,
            output,
            reasoning,
            ..
        } => Some((*prompt, *output, *reasoning)),
        _ => None,
    })
}

pub fn raw(
    db: &Database,
    paths: &GlobalPaths,
    input: RawInput,
    live: Option<LivePrompt>,
    catalog: Option<CatalogLookup>,
) -> Result<RawInfo> {
    let keep = input.include_prompt;
    let p = load_and_prepare(db, paths, &input.session_id, keep, live.as_ref(), catalog)?;
    let mut parts: Vec<RawPart> = Vec::new();
    let mut offset: i64 = 0;
    let push = |parts: &mut Vec<RawPart>, offset: &mut i64, draft: RawDraft| {
        let tokens = draft.tokens.max(0);
        let chars = draft.chars.max(0);
        parts.push(RawPart {
            index: parts.len() as i64,
            slot: draft.slot,
            wire: draft.wire,
            role: draft.role,
            category: draft.category,
            title: draft.title,
            chars,
            tokens,
            offset_tokens: *offset,
            meta: draft.meta,
            r#ref: draft.r#ref,
            text: draft.text,
        });
        *offset += tokens;
    };
    for s in &p.prompt.system {
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::System,
                wire: s.wire.clone(),
                role: RawRole::System,
                category: s.category,
                title: s.label.clone(),
                chars: s.chars,
                tokens: s.tokens,
                r#ref: Some(s.r#ref.clone()),
                meta: None,
                text: if keep { s.text.clone() } else { None },
            },
        );
    }
    if !p.prompt.tools.is_empty() {
        let n = p.prompt.tools.len();
        let text = if keep {
            let inner: Vec<String> = p
                .prompt
                .tools
                .iter()
                .filter_map(|t| t.text.clone())
                .collect();
            Some(format!("[{}]", inner.join(",")))
        } else {
            None
        };
        let chars = text
            .as_ref()
            .map(|t| js_len(t) as i64)
            .unwrap_or_else(|| tools_len(&p.prompt.tools));
        push(
            &mut parts,
            &mut offset,
            RawDraft {
                slot: RawSlot::Tools,
                wire: "tools.definitions[]".into(),
                role: RawRole::Tools,
                category: BucketID::CmCatalog,
                title: format!("Tool definitions ({n})"),
                chars,
                tokens: estimate_tokens(chars, 3.5),
                r#ref: Some(ItemRef::new(ItemRefKind::Tools)),
                meta: Some(format!("{n} {}", if n == 1 { "tool" } else { "tools" })),
                text,
            },
        );
    }
    for it in &p.items {
        if let EpochItem::Wire { part, .. } = it {
            push(&mut parts, &mut offset, (**part).clone());
        }
    }
    Ok(RawInfo {
        session_id: p.session_id.clone(),
        through_seq: p.through_seq,
        source: p.prompt.source,
        model: p.model.clone(),
        measured_prompt: p.measured_prompt,
        parts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000_000;
    const CLAUDE: &str = r#"{"id":"claude-sonnet-4","providerID":"anthropic"}"#;

    fn paths() -> GlobalPaths {
        GlobalPaths {
            home: "/home/dev".into(),
            config: "/home/dev/.config/opencode".into(),
        }
    }

    fn seed_session(db: &Database, id: &str) {
        db.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) \
                 VALUES ('global', '/project', 0, 0, '[]')",
                [],
            )?;
            c.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, version, model, time_created, time_updated) \
                 VALUES (?, 'global', ?, '/project', 'test', ?, 0, 0)",
                rusqlite::params![id, id, CLAUDE],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_msg(db: &Database, sid: &str, seq: i64, id: &str, kind: &str, data: Value) {
        db.with(|c| {
            c.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![id, sid, kind, seq, T0 + seq, T0 + seq, data.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn seed_blob(
        db: &Database,
        sid: &str,
        mid: &str,
        seq: i64,
        mime: &str,
        bytes: i64,
        dims: Option<(i64, i64)>,
    ) -> String {
        use sha2::Digest;
        let raw = format!("blob-{mime}-{bytes}-{seq}");
        let hash: String = sha2::Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        db.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO blob (hash, mime, bytes, width, height, data, time_created) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![
                    hash,
                    mime,
                    bytes,
                    dims.map(|d| d.0),
                    dims.map(|d| d.1),
                    raw.as_bytes(),
                    T0
                ],
            )?;
            c.execute(
                "INSERT OR IGNORE INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, ?, ?, ?)",
                rusqlite::params![sid, mid, hash, seq],
            )?;
            Ok(())
        })
        .unwrap();
        format!("media:{hash}")
    }

    fn bucket(info: &Info, id: BucketID) -> Option<&Bucket> {
        info.buckets.iter().find(|b| b.id == id)
    }

    /// Port of session-context-usage.test.ts "computes unscaled buckets, tool call+result
    /// merges, cache misses, topItems, and 1:1 ItemRef alignment".
    #[test]
    fn context_usage_computes_unscaled_buckets_merges_and_cache_misses() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_core");
        let inst_files = json!([
            {"path": "/home/dev/.config/opencode/AGENTS.md", "content": "Global rules: be concise."},
            {"path": "/project/AGENTS.md", "content": "Local rules: keep PRs small."},
        ]);
        db.with(|c| {
            c.execute(
                "INSERT INTO instruction_blob (hash, value) VALUES ('h-inst', ?)",
                [inst_files.to_string()],
            )?;
            c.execute(
                "INSERT INTO instruction_blob (hash, value) VALUES ('h-cm', ?)",
                [r#"{"catalog":"execute(code)"}"#],
            )?;
            c.execute(
                "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) \
                 VALUES ('ses_slim_core', 1, 1, ?, ?)",
                rusqlite::params![
                    r#"{"core/instructions":"h-inst","core/codemode":"h-cm"}"#,
                    r#"{"core/instructions":"h-inst","core/codemode":"h-cm"}"#
                ],
            )?;
            Ok(())
        })
        .unwrap();
        insert_msg(
            &db,
            "ses_slim_core",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "Run a quick inspection.",
                "skills": [
                    {"id": "sk_empty", "name": "empty"},
                    {"id": "sk_audit", "name": "audit", "text": "Always verify token math."},
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_core",
            2,
            "msg_sys1",
            "system",
            json!({
                "text": "<system-update>Catalog refreshed.</system-update>",
                "metadata": {"instructionSources": ["core/codemode", "core/skill-guidance"]},
                "time": {"created": T0 + 1},
            }),
        );
        let tool =
            |id: &str, name: &str, input: Value, content_text: String, metadata: Option<Value>| {
                let mut state = json!({
                    "status": "completed",
                    "input": input,
                    "content": [{"type": "text", "text": content_text}],
                });
                if let Some(m) = metadata {
                    state["metadata"] = m;
                }
                json!({
                    "type": "tool",
                    "id": id,
                    "name": name,
                    "state": state,
                    "time": {"created": T0 + 2, "ran": T0 + 3, "completed": T0 + 4},
                })
            };
        insert_msg(
            &db,
            "ses_slim_core",
            3,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 200, "output": 120, "reasoning": 300, "cache": {"read": 800, "write": 100}},
                "content": [
                    {"type": "reasoning", "text": "", "native": {"signature": "enc_sig"}},
                    tool("call_cm1", "execute", json!({"code": "return await tools.custom.ping()"}), "pong ".repeat(40), Some(json!({"toolCalls": [{"tool": "custom.ping", "input": {}}]}))),
                    tool("call_r1", "read", json!({"path": "a.ts"}), "alpha ".repeat(30), None),
                    tool("call_r2", "read", json!({"path": "b.ts"}), "beta ".repeat(50), None),
                ],
                "time": {"created": T0 + 2, "completed": T0 + 5},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_core",
            4,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 1600, "output": 90, "reasoning": 0, "cache": {"read": 200, "write": 200}},
                "content": [{"type": "text", "text": "All done!"}],
                "time": {"created": T0 + 6, "completed": T0 + 7},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_core".into(),
                top_items: Some(1),
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_core".into(),
                include_prompt: true,
            },
            None,
            None,
        )
        .unwrap();

        assert_eq!(usage.prompt.source, PromptSource::Estimated);
        assert_eq!(usage.through_seq, 4);
        assert!(!usage.compacted);
        assert_eq!(usage.window.measured, 2000);
        assert_eq!(usage.window.limit, 0);
        assert_eq!(usage.window.last_output, 90);
        assert_eq!(
            usage.estimated_total,
            usage.buckets.iter().map(|b| b.tokens).sum::<i64>()
        );
        assert_eq!(usage.cache.misses, 1);
        assert_eq!(
            usage.cache.last,
            CacheTokens {
                input: 1600,
                cache_read: 200,
                cache_write: 200
            }
        );
        assert_eq!(
            usage.cache.session,
            CacheTokens {
                input: 1800,
                cache_read: 1000,
                cache_write: 300
            }
        );
        assert_eq!(usage.steps.len(), 2);
        assert_eq!(usage.steps[0].seq, 3);
        assert_eq!(usage.steps[1].delta, 900);

        assert!(bucket(&usage, BucketID::AgentsGlobal).is_some_and(|b| b.tokens > 0));
        assert!(bucket(&usage, BucketID::AgentsLocal).is_some_and(|b| b.tokens > 0));

        let reasoning_raw: i64 = raw
            .parts
            .iter()
            .filter(|p| p.category == BucketID::Reasoning)
            .map(|p| p.tokens)
            .sum();
        assert_eq!(reasoning_raw, 300);
        assert!(bucket(&usage, BucketID::Reasoning).is_some_and(|b| b.tokens > 300));

        let files = bucket(&usage, BucketID::Files).unwrap();
        assert_eq!(files.count, 2);
        assert_eq!(files.items.len(), 1);
        assert_eq!(files.items[0].label, "b.ts");

        let cm = bucket(&usage, BucketID::Codemode).unwrap();
        assert_eq!(cm.count, 1);
        assert!(cm.in_tok.unwrap_or(0) > 0 && cm.out_tok.unwrap_or(0) > 0);
        assert_eq!(cm.in_tok.unwrap() + cm.out_tok.unwrap(), cm.tokens);
        let cm_ref = cm.items[0].r#ref.clone().unwrap();
        assert_eq!(cm_ref.kind, ItemRefKind::Part);
        assert_eq!(cm_ref.message_id.as_deref(), Some("msg_a1"));
        assert_eq!(cm_ref.part_id.as_deref(), Some("call_cm1"));
        assert_eq!(cm_ref.tool_name.as_deref(), Some("execute"));
        assert_eq!(
            raw.parts
                .iter()
                .filter(|p| p
                    .r#ref
                    .as_ref()
                    .is_some_and(|r| r.part_id.as_deref() == Some("call_cm1")))
                .count(),
            2
        );

        assert!(raw.parts.iter().any(|p| {
            p.r#ref
                .as_ref()
                .is_some_and(|r| r.message_id.as_deref() == Some("msg_a2"))
        }));
        let mut off = 0i64;
        for p in &raw.parts {
            assert_eq!(p.offset_tokens, off);
            off += p.tokens;
        }
        for b in &usage.buckets {
            for it in &b.items {
                if let Some(r) = &it.r#ref {
                    assert!(
                        raw.parts.iter().any(|p| p.r#ref.as_ref() == Some(r)),
                        "bucket item ref {r:?} has a raw part"
                    );
                }
            }
        }
        let v = serde_json::to_value(&usage).unwrap();
        assert_eq!(v["sessionID"], "ses_slim_core");
        assert_eq!(v["throughSeq"], 4);
        assert_eq!(v["window"]["lastOutput"], 90);
    }

    /// Port of session-context-usage.test.ts "sizes zero-blob FileRef image/pdf/audio/video
    /// attachments and tool refs via estimateMedia" (adapted: no blob-hydration spy exists
    /// in Rust; the refs-kept path is what upstream's spy guards).
    #[test]
    fn context_usage_sizes_blob_ref_media_via_estimate_media() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_media");
        let img_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_u1",
            1,
            "image/png",
            12_000,
            Some((800, 600)),
        );
        let aud_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_u1",
            1,
            "audio/mpeg",
            65_000,
            None,
        );
        let vid_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_a1",
            2,
            "video/mp4",
            1_500_000,
            None,
        );
        insert_msg(
            &db,
            "ses_slim_media",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "Check media.",
                "files": [
                    {"mime": "application/octet-stream", "name": "skip.bin", "data": "eA==", "source": {"type": "inline"}},
                    {"mime": "image/png", "name": "shot.png", "uri": img_uri, "source": {"type": "inline"}},
                    {"mime": "audio/mpeg", "name": "clip.mp3", "uri": aud_uri, "source": {"type": "inline"}},
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_media",
            2,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 500, "output": 40, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "content": [{
                    "type": "tool",
                    "id": "call_vid",
                    "name": "read",
                    "state": {
                        "status": "completed",
                        "input": {"path": "demo.mp4"},
                        "content": [{"type": "file", "mime": "video/mp4", "name": "demo.mp4", "uri": vid_uri}],
                    },
                    "time": {"created": T0 + 1, "ran": T0 + 2, "completed": T0 + 3},
                }],
                "time": {"created": T0 + 1, "completed": T0 + 4},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_media",
            3,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 600, "output": 20, "reasoning": 0, "cache": {"read": 4000, "write": 0}},
                "content": [{"type": "text", "text": "Looks good."}],
                "time": {"created": T0 + 5, "completed": T0 + 6},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_media".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_media".into(),
                include_prompt: false,
            },
            None,
            None,
        )
        .unwrap();
        let expected = estimate_media("image/png", ceil_div(12_000, 3) * 4)
            + estimate_media("audio/mpeg", ceil_div(65_000, 3) * 4)
            + estimate_media("video/mp4", ceil_div(1_500_000, 3) * 4);
        assert_eq!(usage.media.count, 3);
        assert_eq!(usage.media.bytes, 12_000 + 65_000 + 1_500_000);
        assert_eq!(
            usage.media.dims,
            Some(vec![MediaDim {
                width: 800,
                height: 600,
                mime: "image/png".into(),
            }])
        );
        assert_eq!(
            raw.parts
                .iter()
                .filter(|p| p.category == BucketID::Media)
                .map(|p| p.tokens)
                .sum::<i64>(),
            expected
        );
        assert!(bucket(&usage, BucketID::Media).is_some_and(|b| b.tokens > 0));
    }

    /// Port of session-context-usage.test.ts "respects compaction boundary, hydrates keepID
    /// recent text, and matches live prompt toolsJson length" (adapted: the live selection
    /// is supplied directly instead of through a mocked SessionContext service).
    #[test]
    fn context_usage_compaction_boundary_live_prompt_and_tools_text() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_live_comp");
        insert_msg(
            &db,
            "ses_slim_live_comp",
            1,
            "msg_old",
            "user",
            json!({"text": "Ancient pre-compaction message.", "time": {"created": T0}}),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            2,
            "msg_kept",
            "user",
            json!({"text": "Kept tail note for recent-context.", "time": {"created": T0 + 1}}),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            3,
            "msg_cmp",
            "compaction",
            json!({
                "status": "completed",
                "reason": "auto",
                "summary": "Earlier work completed.",
                "metadata": {"keepID": "msg_kept"},
                "time": {"created": T0 + 2},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            4,
            "msg_u2",
            "user",
            json!({"text": "Continue.", "time": {"created": T0 + 3}}),
        );

        let live = LivePrompt {
            agent_id: "build".into(),
            agent_system: None,
            rendered: vec![(
                "core/instructions".into(),
                "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal\n\nInstructions from: /project/AGENTS.md\nLocal".into(),
            )],
            tools: vec![
                LiveTool {
                    name: "execute".into(),
                    description: "Run JS".into(),
                    input_schema: json!({"type": "object"}),
                },
                LiveTool {
                    name: "skill".into(),
                    description: "Load skill".into(),
                    input_schema: json!({"type": "object"}),
                },
            ],
        };
        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_live_comp".into(),
                top_items: None,
                include_text: true,
            },
            Some(live.clone()),
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_live_comp".into(),
                include_prompt: true,
            },
            Some(live),
            None,
        )
        .unwrap();

        assert!(usage.compacted);
        assert_eq!(usage.compaction_count, 1);
        assert_eq!(usage.prompt.source, PromptSource::Live);
        assert!(!raw.parts.iter().any(|p| {
            p.r#ref
                .as_ref()
                .is_some_and(|r| r.message_id.as_deref() == Some("msg_old"))
        }));
        let cmp_part = raw
            .parts
            .iter()
            .find(|p| {
                p.r#ref
                    .as_ref()
                    .is_some_and(|r| r.kind == ItemRefKind::Compaction)
            })
            .unwrap();
        assert_eq!(
            cmp_part.r#ref.as_ref().unwrap().message_id.as_deref(),
            Some("msg_cmp")
        );
        assert!(
            cmp_part.chars
                > ("Earlier work completed.".len() + "Kept tail note for recent-context.".len())
                    as i64,
            "checkpoint carries the kept recent text"
        );
        assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsGlobal));
        assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsLocal));
        let tools_part = raw.parts.iter().find(|p| p.slot == RawSlot::Tools).unwrap();
        assert_eq!(tools_part.r#ref.as_ref().unwrap().kind, ItemRefKind::Tools);
        assert_eq!(
            tools_part.chars,
            js_len(tools_part.text.as_ref().unwrap()) as i64
        );
    }

    /// Port of session-context-usage.test.ts "fails with Session.NotFoundError for unknown session".
    #[test]
    fn context_usage_unknown_session_is_not_found() {
        let db = Database::memory().unwrap();
        let err = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_missing".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err:?}");
    }

    /// Port of session-context-usage.test.ts "ignores zero-usage assistant steps and
    /// preserves original indices across deduplicated inline media".
    #[test]
    fn context_usage_zero_steps_and_deduped_media_indices() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_zero_dedupe");
        let dup_png = "iVBORw0KGgo=";
        let pdf_data = "JVBERi0xLjQK";
        let u1a = seed_blob(
            &db,
            "ses_slim_zero_dedupe",
            "msg_u1",
            1,
            "image/png",
            2048,
            Some((100, 100)),
        );
        let u1b = seed_blob(
            &db,
            "ses_slim_zero_dedupe",
            "msg_u1",
            1,
            "image/png",
            4096,
            Some((200, 200)),
        );
        let file = |mime: &str, name: &str, extra: Value| {
            let mut f = json!({
                "mime": mime,
                "name": name,
                "source": {"type": "inline"},
            });
            f.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            f
        };
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "compare @img.png @pasted.png",
                "files": [
                    file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                    file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                    file("image/bmp", "skip.bmp", json!({"data": dup_png})),
                    file("application/pdf", "spec.pdf", json!({"data": pdf_data})),
                    file("image/png", "pasted.png", json!({"uri": u1a, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
                    file("image/png", "pasted.png", json!({"uri": u1b, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            2,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 5000, "output": 100, "reasoning": 400, "cache": {"read": 0, "write": 0}},
                "content": [
                    {"type": "reasoning", "text": ""},
                    {"type": "text", "text": "working"},
                ],
                "time": {"created": T0 + 1, "completed": T0 + 2},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            3,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "content": [{"type": "text", "text": "done"}],
                "time": {"created": T0 + 3, "completed": T0 + 4},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_zero_dedupe".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_zero_dedupe".into(),
                include_prompt: false,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(usage.through_seq, 3);
        assert_eq!(usage.window.measured, 5000);
        assert_eq!(usage.steps.len(), 1);
        assert_eq!(usage.steps[0].seq, 2);

        let media_parts: Vec<(Option<i64>, String, Option<String>)> = raw
            .parts
            .iter()
            .filter(|p| p.category == BucketID::Media)
            .map(|p| {
                (
                    p.r#ref.as_ref().and_then(|r| r.index),
                    p.title.clone(),
                    p.meta.clone(),
                )
            })
            .collect();
        assert_eq!(
            media_parts,
            vec![
                (
                    Some(0),
                    "img.png".to_string(),
                    Some("image/png".to_string())
                ),
                (
                    Some(3),
                    "spec.pdf".to_string(),
                    Some("application/pdf".to_string())
                ),
                (
                    Some(4),
                    "pasted.png".to_string(),
                    Some("image/png".to_string())
                ),
                (
                    Some(5),
                    "pasted.png".to_string(),
                    Some("image/png".to_string())
                ),
            ]
        );
        assert_eq!(usage.media.count, 4);
    }
}

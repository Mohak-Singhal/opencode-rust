//! Wire-level context usage processing.

use super::*;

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

pub(super) fn project_messages(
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

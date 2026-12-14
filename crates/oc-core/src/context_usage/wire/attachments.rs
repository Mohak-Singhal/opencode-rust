//! Rendering file and media attachments the way they reach the model.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::{RowMsg, is_media_mime, str_at};

/// `stubFile`: a ref file (`uri` present) loses uri/bytes/width/height and carries the uri
/// as its data for media mimes, "" otherwise.
pub(super) fn stub_file(file: &Value) -> Value {
    if !file.is_object() || file.get("uri").is_none() {
        return file.clone();
    }
    let uri = file
        .get("uri")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mime = str_at(file, "mime");
    let mut obj = file.as_object().expect("checked is_object above").clone();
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
pub(super) fn stubbed(msg: &RowMsg) -> Value {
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

pub(super) fn file_location(file: &Value) -> Option<String> {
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

pub(super) fn b64_decode_text(data: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}

pub(super) fn wire_text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub(super) fn wire_msg(role: &str, content: Vec<Value>) -> Value {
    json!({"role": role, "content": content})
}

/// `mediaLabel(file, labelAllInline)`.
pub(super) fn media_label(file: &Value, label_all_inline: bool) -> Option<String> {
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
                return Some(format!(
                    "Attached file ({}): {name}",
                    mention.expect("mention_name is Some only when mention is Some")
                ));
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
pub(super) fn attachment_content(file: &Value, label_all_inline: bool) -> Vec<Value> {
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
                    str_at(
                        source.expect("source type was read from Some(source)"),
                        "uri",
                    )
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
                    str_at(
                        source.expect("source type was read from Some(source)"),
                        "uri",
                    )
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

pub(super) fn mention_text(file: &Value) -> Option<&str> {
    file.get("mention")
        .and_then(|m| m.get("text"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
}

/// `userAttachmentContent` over stubbed files.
pub(super) fn user_attachment_content(files: &[Value]) -> Vec<Value> {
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

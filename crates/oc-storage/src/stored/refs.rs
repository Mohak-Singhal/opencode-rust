//! Recognising `media:<sha256>` refs and the blob hashes a message names.

use std::collections::HashSet;

use serde_json::Value;

/// `Prompt.MediaRef`: `media:` and 64 lowercase hex digits.
pub fn is_media_ref(uri: &str) -> bool {
    uri.strip_prefix("media:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(super) fn ref_hash(uri: &str) -> &str {
    &uri["media:".len()..]
}

pub(super) fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `SessionStored.FileRef`: a user file whose bytes live in `blob`.
pub(super) fn is_file_ref(file: &Value) -> bool {
    str_field(file, "uri").is_some_and(is_media_ref) && str_field(file, "mime").is_some()
}

/// `SessionStored.ToolFileRef`: a tool result file whose bytes live in `blob`.
pub(super) fn is_tool_file_ref(item: &Value) -> bool {
    str_field(item, "type") == Some("file")
        && str_field(item, "uri").is_some_and(is_media_ref)
        && str_field(item, "mime").is_some()
}

/// Content items of a settled tool part (`completed` / `error`).
fn tool_items(part: &Value) -> Option<&Vec<Value>> {
    if str_field(part, "type") != Some("tool") {
        return None;
    }
    let state = part.get("state")?;
    match str_field(state, "status") {
        Some("completed") | Some("error") => state.get("content").and_then(Value::as_array),
        _ => None,
    }
}

pub(super) fn tool_items_mut(part: &mut Value) -> Option<&mut Vec<Value>> {
    if str_field(part, "type") != Some("tool") {
        return None;
    }
    let state = part.get_mut("state")?;
    match str_field(state, "status") {
        Some("completed") | Some("error") => state.get_mut("content").and_then(Value::as_array_mut),
        _ => None,
    }
}

/// `collect`: every blob hash a stored message row or inbox payload names.
pub fn hashes_of(data: &Value) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(files) = data.get("files").and_then(Value::as_array) {
        for f in files.iter().filter(|f| is_file_ref(f)) {
            out.insert(ref_hash(str_field(f, "uri").unwrap_or_default()).to_string());
        }
    }
    if let Some(content) = data.get("content").and_then(Value::as_array) {
        for part in content {
            for item in tool_items(part)
                .into_iter()
                .flatten()
                .filter(|i| is_tool_file_ref(i))
            {
                out.insert(ref_hash(str_field(item, "uri").unwrap_or_default()).to_string());
            }
        }
    }
    out
}

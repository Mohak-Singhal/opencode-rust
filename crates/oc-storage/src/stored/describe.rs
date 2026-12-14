//! Blob metadata for clients that fetch bytes themselves, and ref stripping and restoring.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params_from_iter};
use serde_json::{Map, Value, json};

use super::{
    BATCH, MessageRow, hashes_of, inline_file, inline_tool_item, is_file_ref, is_tool_file_ref,
    placeholders, ref_hash, str_field, tool_items_mut, with_parts,
};

/// What a client that fetches bytes itself learns about a blob (`SessionBlob.Meta`).
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub bytes: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
}

/// `loadMeta`: size and dimensions of the referenced blobs among `hashes`.
fn load_meta(c: &Connection, hashes: &HashSet<String>) -> rusqlite::Result<HashMap<String, Meta>> {
    let all: Vec<&String> = hashes.iter().collect();
    let mut out = HashMap::new();
    for chunk in all.chunks(BATCH) {
        let mut s = c.prepare(&format!(
            "SELECT hash, bytes, width, height FROM blob WHERE hash IN ({}) AND EXISTS (SELECT 1 FROM blob_ref WHERE blob_ref.hash = blob.hash)",
            placeholders(chunk.len())
        ))?;
        let rows = s.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                Meta {
                    bytes: r.get(1)?,
                    width: r.get(2)?,
                    height: r.get(3)?,
                },
            ))
        })?;
        for row in rows {
            let (hash, meta) = row?;
            out.insert(hash, meta);
        }
    }
    Ok(out)
}

/// `keepFile`: a ref whose blob is gone or no longer referenced reads as the unavailable placeholder.
fn keep_file(file: &mut Value, meta: &HashMap<String, Meta>) {
    if is_file_ref(file) && !meta.contains_key(ref_hash(str_field(file, "uri").unwrap_or_default()))
    {
        inline_file(file, &HashMap::new());
    }
}

fn keep_tool_item(item: &mut Value, meta: &HashMap<String, Meta>) {
    if is_tool_file_ref(item)
        && !meta.contains_key(ref_hash(str_field(item, "uri").unwrap_or_default()))
    {
        inline_tool_item(item, &HashMap::new());
    }
}

/// `describe`: a kept user file ref as `Prompt.MediaFileAttachment` encodes it (`data` removed; then
/// `uri`, `bytes`, `width`, `height` after the attachment fields).
fn describe_file(file: &mut Value, meta: &HashMap<String, Meta>) {
    let Some(obj) = file.as_object_mut() else {
        return;
    };
    let Some(uri) = obj.get("uri").and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    obj.shift_remove("data");
    obj.shift_remove("uri");
    obj.insert("uri".into(), Value::String(uri.clone()));
    if let Some(m) = meta.get(ref_hash(&uri)) {
        obj.insert("bytes".into(), json!(m.bytes));
        if let Some(w) = m.width {
            obj.insert("width".into(), json!(w));
        }
        if let Some(h) = m.height {
            obj.insert("height".into(), json!(h));
        }
    }
}

/// `keepRefs` on stored message rows: refs stay, except those whose blob is gone or unreferenced. Returns the
/// metadata of every blob still named.
pub fn keep_refs<R: MessageRow>(
    c: &Connection,
    rows: &mut [R],
) -> rusqlite::Result<HashMap<String, Meta>> {
    with_parts(c, rows)?;
    let mut parsed: Vec<Option<Value>> = Vec::with_capacity(rows.len());
    let mut hashes = HashSet::new();
    for r in rows.iter_mut() {
        let (_, _, data) = r.row();
        if !data.contains("\"media:") {
            parsed.push(None);
            continue;
        }
        let value: Option<Value> = serde_json::from_str(data).ok();
        let found = value.as_ref().map(hashes_of).unwrap_or_default();
        if found.is_empty() {
            parsed.push(None);
            continue;
        }
        hashes.extend(found);
        parsed.push(value);
    }
    let meta = load_meta(c, &hashes)?;
    for (r, value) in rows.iter_mut().zip(parsed) {
        let Some(mut value) = value else { continue };
        if let Some(files) = value.get_mut("files").and_then(Value::as_array_mut)
            && files.iter().any(is_file_ref)
        {
            for f in files.iter_mut() {
                keep_file(f, &meta);
            }
        } else if let Some(content) = value.get_mut("content").and_then(Value::as_array_mut) {
            for part in content.iter_mut() {
                if let Some(items) = tool_items_mut(part) {
                    for item in items.iter_mut() {
                        keep_tool_item(item, &meta);
                    }
                }
            }
        }
        let (_, _, data) = r.row();
        *data = value.to_string();
    }
    Ok(meta)
}

/// `keepInboxRefs` on inbox payloads.
pub fn keep_inbox_refs(
    c: &Connection,
    payloads: &mut [&mut Value],
) -> rusqlite::Result<HashMap<String, Meta>> {
    let mut hashes = HashSet::new();
    for p in payloads.iter() {
        hashes.extend(hashes_of(p));
    }
    let meta = load_meta(c, &hashes)?;
    for p in payloads.iter_mut() {
        if let Some(files) = p.get_mut("files").and_then(Value::as_array_mut)
            && files.iter().any(is_file_ref)
        {
            for f in files.iter_mut() {
                keep_file(f, &meta);
            }
        }
    }
    Ok(meta)
}

/// `describe` on a decoded message or payload's `files`: each file that is a ref is encoded as a media
/// attachment with its blob's size and dimensions.
pub fn describe(files: &mut [Value], meta: &HashMap<String, Meta>) {
    for f in files.iter_mut() {
        if f.get("uri").is_some() {
            describe_file(f, meta);
        }
    }
}

/// A user message (or payload) whose `files` keep refs, made decodable by the typed schema: each ref file gets
/// an empty `data` in place of its `uri`. Returns the value and `(index, uri)` of each such file.
pub fn without_refs(mut value: Value) -> (Value, Vec<(usize, String)>) {
    let mut refs = Vec::new();
    if let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) {
        for (i, f) in files.iter_mut().enumerate() {
            if !is_file_ref(f) {
                continue;
            }
            let Some(obj) = f.as_object_mut() else {
                continue;
            };
            let uri = obj
                .shift_remove("uri")
                .and_then(|u| u.as_str().map(str::to_string))
                .unwrap_or_default();
            obj.insert("data".into(), Value::String(String::new()));
            refs.push((i, uri));
        }
    }
    (value, refs)
}

/// Undoes [`without_refs`] on the encoded value: `data` dropped and `uri` appended, as `fileRef` stores them.
pub fn restore_refs(value: &mut Value, refs: &[(usize, String)]) {
    if refs.is_empty() {
        return;
    }
    let Some(files) = value.get_mut("files").and_then(Value::as_array_mut) else {
        return;
    };
    for (i, uri) in refs {
        if let Some(obj) = files.get_mut(*i).and_then(Value::as_object_mut) {
            obj.shift_remove("data");
            obj.insert("uri".into(), Value::String(uri.clone()));
        }
    }
}

/// Parse a stored JSON object, `{}` when it is not one.
pub fn parse_object(data: &str) -> Map<String, Value> {
    match serde_json::from_str(data) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

//! Reading blobs back: inlining refs into message data.

use std::collections::{HashMap, HashSet};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde_json::{Value, json};

use super::{
    BATCH, MessageRow, hashes_of, is_file_ref, is_tool_file_ref, placeholders, ref_hash, str_field,
    tool_items_mut, with_parts,
};

/// A ref whose blob is gone reads as this text, so clients and the model never see a bare ref.
fn unavailable(mime: &str, name: Option<&str>) -> String {
    match name {
        None => format!("[media unavailable: {mime}]"),
        Some(name) => format!("[media unavailable: {name} ({mime})]"),
    }
}

pub(super) fn inline_file(file: &mut Value, blobs: &HashMap<String, String>) {
    if !is_file_ref(file) {
        return;
    }
    let Some(obj) = file.as_object_mut() else {
        return;
    };
    let uri = obj
        .shift_remove("uri")
        .and_then(|u| u.as_str().map(str::to_string))
        .unwrap_or_default();
    match blobs.get(ref_hash(&uri)) {
        Some(data) => {
            obj.insert("data".into(), Value::String(data.clone()));
        }
        None => {
            let mime = obj
                .get("mime")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let name = obj.get("name").and_then(Value::as_str).map(str::to_string);
            obj.insert(
                "data".into(),
                Value::String(STANDARD.encode(unavailable(&mime, name.as_deref()))),
            );
            obj.insert("mime".into(), Value::String("text/plain".into()));
        }
    }
}

pub(super) fn inline_tool_item(item: &mut Value, blobs: &HashMap<String, String>) {
    if !is_tool_file_ref(item) {
        return;
    }
    let uri = str_field(item, "uri").unwrap_or_default().to_string();
    let mime = str_field(item, "mime").unwrap_or_default().to_string();
    match blobs.get(ref_hash(&uri)) {
        Some(data) => item["uri"] = Value::String(format!("data:{mime};base64,{data}")),
        None => {
            *item = json!({ "type": "text", "text": unavailable(&mime, str_field(item, "name")) })
        }
    }
}

/// Base64 bytes of the given blobs, 500 hashes per query.
fn load_blobs(
    c: &Connection,
    hashes: &HashSet<String>,
) -> rusqlite::Result<HashMap<String, String>> {
    let all: Vec<&String> = hashes.iter().collect();
    let mut out = HashMap::new();
    for chunk in all.chunks(BATCH) {
        let mut s = c.prepare(&format!(
            "SELECT hash, data FROM blob WHERE hash IN ({})",
            placeholders(chunk.len())
        ))?;
        let rows = s.query_map(params_from_iter(chunk.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        for row in rows {
            let (hash, data) = row?;
            out.insert(hash, STANDARD.encode(data));
        }
    }
    Ok(out)
}

/// `rewriteMessage` with `inlineFile` / `inlineToolItem`.
fn inline_message(data: &mut Value, blobs: &HashMap<String, String>) {
    if let Some(files) = data.get_mut("files").and_then(Value::as_array_mut)
        && files.iter().any(is_file_ref)
    {
        for f in files.iter_mut() {
            inline_file(f, blobs);
        }
        return;
    }
    if let Some(content) = data.get_mut("content").and_then(Value::as_array_mut) {
        for part in content.iter_mut() {
            if let Some(items) = tool_items_mut(part) {
                for item in items.iter_mut() {
                    inline_tool_item(item, blobs);
                }
            }
        }
    }
}

/// `SessionBlob.hydrate`: restores inline media for the refs in `session_message` rows. Rows
/// without refs are left untouched.
pub fn hydrate<R: MessageRow>(c: &Connection, rows: &mut [R]) -> rusqlite::Result<()> {
    let mut parsed: Vec<Option<Value>> = Vec::with_capacity(rows.len());
    let mut hashes = HashSet::new();
    for r in rows.iter_mut() {
        let (_, _, data) = r.row();
        // Cheap pre-check: a row naming no ref is never parsed.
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
    if hashes.is_empty() {
        return Ok(());
    }
    let blobs = load_blobs(c, &hashes)?;
    for (r, value) in rows.iter_mut().zip(parsed) {
        let Some(mut value) = value else { continue };
        inline_message(&mut value, &blobs);
        let (_, _, data) = r.row();
        *data = value.to_string();
    }
    Ok(())
}

/// `withParts` then `hydrate`: what every read that returns messages sees.
pub fn restore<R: MessageRow>(c: &Connection, rows: &mut [R]) -> rusqlite::Result<()> {
    with_parts(c, rows)?;
    hydrate(c, rows)
}

/// `SessionBlob.hydrateInbox`: restores inline media for the refs in `session_inbox` payloads.
pub fn hydrate_inbox(c: &Connection, payloads: &mut [&mut Value]) -> rusqlite::Result<()> {
    let mut hashes = HashSet::new();
    for p in payloads.iter() {
        if let Some(files) = p.get("files").and_then(Value::as_array) {
            for f in files.iter().filter(|f| is_file_ref(f)) {
                hashes.insert(ref_hash(str_field(f, "uri").unwrap_or_default()).to_string());
            }
        }
    }
    if hashes.is_empty() {
        return Ok(());
    }
    let blobs = load_blobs(c, &hashes)?;
    for p in payloads.iter_mut() {
        if let Some(files) = p.get_mut("files").and_then(Value::as_array_mut)
            && files.iter().any(is_file_ref)
        {
            for f in files.iter_mut() {
                inline_file(f, &blobs);
            }
        }
    }
    Ok(())
}

/// `SessionBlob.read`: a blob's mime and bytes, only while some message or inbox item references it.
pub fn read_blob(c: &Connection, hash: &str) -> rusqlite::Result<Option<(String, Vec<u8>)>> {
    c.query_row(
        "SELECT mime, data FROM blob WHERE hash = ? AND EXISTS (SELECT 1 FROM blob_ref WHERE blob_ref.hash = blob.hash)",
        [hash],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

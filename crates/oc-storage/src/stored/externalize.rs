//! Taking media out of message data into blobs.

use std::collections::HashSet;

use rusqlite::{Connection, params};
use serde_json::Value;

use super::{is_file_ref, record_hashes, str_field, tool_items_mut};

/// Node `Buffer.from(s, "base64")`: both alphabets, whitespace and other characters skipped, stops at `=`.
fn node_base64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// A blob taken out of a row, not yet saved.
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub hash: String,
    pub mime: String,
    pub data: Vec<u8>,
}

/// Blobs taken out of one row, by hash, in the order they were first named.
#[derive(Debug, Default)]
pub struct Taken(Vec<Pending>);

impl Taken {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn hashes(&self) -> HashSet<String> {
        self.0.iter().map(|p| p.hash.clone()).collect()
    }

    pub fn blobs(&self) -> &[Pending] {
        &self.0
    }

    /// `take`: the ref of `raw`, recording its blob the first time.
    fn take(&mut self, raw: Vec<u8>, mime: &str) -> String {
        let hash = oc_util::hash::sha256(&raw);
        if !self.0.iter().any(|p| p.hash == hash) {
            self.0.push(Pending {
                hash: hash.clone(),
                mime: mime.to_string(),
                data: raw,
            });
        }
        format!("media:{hash}")
    }
}

/// `DATA_URI` (`^data:[^,]*;base64,(.*)$`, dot-all): the payload of a base64 `data:` URI.
fn data_uri_payload(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    rest[..comma]
        .ends_with(";base64")
        .then(|| &rest[comma + 1..])
}

/// `fileRef`: an inline user file becomes a ref (`data` dropped, `uri` appended); refs pass through.
fn file_ref(taken: &mut Taken, file: &mut Value) {
    if is_file_ref(file) {
        return;
    }
    let Some(obj) = file.as_object_mut() else {
        return;
    };
    let data = obj
        .shift_remove("data")
        .and_then(|d| d.as_str().map(str::to_string))
        .unwrap_or_default();
    let mime = obj
        .get("mime")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let uri = taken.take(node_base64_decode(&data), &mime);
    obj.insert("uri".into(), Value::String(uri));
}

/// `toolRef`: a tool result file with a base64 `data:` URI becomes a ref.
fn tool_ref(taken: &mut Taken, item: &mut Value) {
    if str_field(item, "type") != Some("file") {
        return;
    }
    let Some(payload) = str_field(item, "uri")
        .and_then(data_uri_payload)
        .map(str::to_string)
    else {
        return;
    };
    let mime = str_field(item, "mime").unwrap_or_default().to_string();
    let uri = taken.take(node_base64_decode(&payload), &mime);
    item["uri"] = Value::String(uri);
}

/// `externalizePayload` / `externalize` with the flag on: a user message's (or inbox user payload's)
/// inline files, or an assistant message's tool `data:` files, become refs. `kind` is the row type.
pub fn externalize(kind: &str, data: &mut Value) -> Taken {
    let mut taken = Taken::default();
    match kind {
        "user" => {
            if let Some(files) = data.get_mut("files").and_then(Value::as_array_mut) {
                for f in files.iter_mut() {
                    file_ref(&mut taken, f);
                }
            }
        }
        "assistant" => {
            if let Some(content) = data.get_mut("content").and_then(Value::as_array_mut) {
                for part in content.iter_mut() {
                    if let Some(items) = tool_items_mut(part) {
                        for item in items.iter_mut() {
                            tool_ref(&mut taken, item);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    taken
}

/// `split`: moves a stored row's inline media into blobs whatever the flag says (forks and imports):
/// files when some file is inline, else tool `data:` files.
pub fn split(data: &mut Value) -> Taken {
    let mut taken = Taken::default();
    let inline_files = data
        .get("files")
        .and_then(Value::as_array)
        .is_some_and(|f| f.iter().any(|f| !is_file_ref(f)));
    if inline_files {
        for f in data
            .get_mut("files")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            file_ref(&mut taken, f);
        }
    } else if let Some(content) = data.get_mut("content").and_then(Value::as_array_mut) {
        for part in content.iter_mut() {
            if let Some(items) = tool_items_mut(part) {
                for item in items.iter_mut() {
                    tool_ref(&mut taken, item);
                }
            }
        }
    }
    taken
}

/// `save`: inserts blobs, keeping any that already exist.
pub fn save(c: &Connection, taken: &Taken) -> rusqlite::Result<()> {
    let now = crate::db::now_ms();
    for blob in taken.blobs() {
        c.execute(
            "INSERT INTO blob (hash, mime, bytes, width, height, data, time_created) VALUES (?, ?, ?, NULL, NULL, ?, ?) ON CONFLICT DO NOTHING",
            params![blob.hash, blob.mime, blob.data.len() as i64, blob.data, now],
        )?;
    }
    Ok(())
}

/// `recordHashes`: refs for the given hashes only (what an import took out of its own data).
pub fn record_taken(
    c: &Connection,
    session: &str,
    message: &str,
    seq: i64,
    hashes: &HashSet<String>,
) -> rusqlite::Result<()> {
    record_hashes(c, session, message, seq, hashes)
}

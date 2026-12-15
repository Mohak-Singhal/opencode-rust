//! REPL heap snapshot encoding, decoding, and snapshot metadata inspection.

use std::collections::HashMap;

use base64::Engine as _;

use crate::interp::{Env, Rt};
use crate::object::{Obj, ObjKind, Slot};
use crate::value::{JsStr, Value};

mod decode;
mod encode;

pub(super) use decode::decode_snapshot;
pub(super) use encode::{encode_snapshot, encode_value_alone};

// ---------------------------------------------------------------------------
// Graph serialization
// ---------------------------------------------------------------------------

fn enc_units(units: &[u16]) -> String {
    let mut bytes = Vec::with_capacity(units.len() * 2);
    for u in units {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn dec_units(s: &str) -> Result<Vec<u16>, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s)
        .map_err(|e| format!("bad repl string encoding: {e}"))?;
    if bytes.len() % 2 != 0 {
        return Err("odd repl string byte length".into());
    }
    Ok(bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect())
}

fn enc_jsstr(s: &JsStr) -> String {
    enc_units(s.units())
}

fn dec_jsstr(s: &str) -> Result<JsStr, String> {
    Ok(JsStr::from_units(dec_units(s)?))
}

/// Builtin prototype objects by stable name, for proto references.
fn builtin_protos(rt: &Rt) -> Vec<(String, Obj)> {
    let b = &rt.builtins;
    let mut out: Vec<(String, Obj)> = vec![
        ("Object".into(), b.object.clone()),
        ("Function".into(), b.function.clone()),
        ("Array".into(), b.array.clone()),
        ("String".into(), b.string.clone()),
        ("Number".into(), b.number.clone()),
        ("BigInt".into(), b.bigint.clone()),
        ("Boolean".into(), b.boolean.clone()),
        ("Symbol".into(), b.symbol.clone()),
        ("Date".into(), b.date.clone()),
        ("RegExp".into(), b.regexp.clone()),
        ("Map".into(), b.map.clone()),
        ("Set".into(), b.set.clone()),
        ("WeakMap".into(), b.weak_map.clone()),
        ("WeakSet".into(), b.weak_set.clone()),
        ("URL".into(), b.url.clone()),
        ("URLSearchParams".into(), b.url_search_params.clone()),
        ("Headers".into(), b.headers.clone()),
        ("Uint8Array".into(), b.uint8_array.clone()),
        ("Buffer".into(), b.buffer.clone()),
        ("TextEncoder".into(), b.text_encoder.clone()),
        ("TextDecoder".into(), b.text_decoder.clone()),
        ("Promise".into(), b.promise.clone()),
        ("Iterator".into(), b.iterator.clone()),
        ("IteratorHelper".into(), b.iterator_helper.clone()),
        ("AsyncIterator".into(), b.async_iterator.clone()),
        ("Generator".into(), b.generator.clone()),
        ("AsyncGenerator".into(), b.async_generator.clone()),
    ];
    for (t, obj) in &b.errors {
        out.push((format!("Error:{}", t.name()), obj.clone()));
    }
    out
}

/// Walk builtin prototypes (and optionally initial global bindings) collecting
/// native function objects by `ProtoName.key` / `global.name` paths.
fn builtin_fn_paths(rt: &Rt, global: &Env, include_globals: bool) -> HashMap<usize, String> {
    fn walk(path_prefix: &str, obj: &Obj, map: &mut HashMap<usize, String>) {
        for (key, slot) in obj.0.props.borrow().iter() {
            let Slot::Data { value, .. } = slot else {
                continue;
            };
            let Value::Object(f) = value else { continue };
            if matches!(f.kind(), ObjKind::Function(_))
                && let Some(k) = key.as_str()
            {
                map.entry(f.addr())
                    .or_insert_with(|| format!("{path_prefix}.{}", k.to_rust()));
            }
        }
    }
    let mut map = HashMap::new();
    for (name, proto) in builtin_protos(rt) {
        walk(&name, &proto, &mut map);
    }
    if include_globals {
        let vars = global.vars.borrow();
        for (name, binding) in vars.iter() {
            if let Value::Object(f) = &binding.value
                && matches!(f.kind(), ObjKind::Function(_))
            {
                map.entry(f.addr())
                    .or_insert_with(|| format!("global.{name}"));
            }
        }
    }
    map
}

pub(super) struct Restored {
    pub(super) cell_counter: u64,
    pub(super) last_cells: HashMap<String, u64>,
}

/// True if snapshot bytes represent a suspended mid-cell session
/// (upstream `isSuspendedSession`): parses the JSON header.
pub fn is_suspended_session(bytes: &[u8]) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    doc.get("header")
        .and_then(|h| h.get("session"))
        .and_then(|s| s.get("suspended"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// True if snapshot bytes are a psychoscript snapshot document (the JSON
/// `{format: 5, header, roots, records}` shape `CodeMode.toBytes` emits
/// since psychoscript 0.16; format 4 is the pre-0.16 shape, still routed
/// here so restore can mismatch-reset; the Rust port's own serializer
/// writes format 1): used to prove Bun-backed REPL persistence stores
/// upstream bytes.
pub fn is_psychoscript_snapshot(bytes: &[u8]) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    matches!(
        doc.get("format").and_then(|v| v.as_u64()),
        Some(4) | Some(5)
    ) && doc.get("header").is_some()
        && doc.get("records").is_some()
        && doc.get("roots").is_some()
}

/// True if a suspended snapshot's pending cells contain `run_id`
/// (upstream `snapshotContainsRun`: roots[5] -> Map("cells") -> items runId).
pub fn snapshot_contains_run(bytes: &[u8], run_id: &str) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return false;
    };
    // Format 5 carries the suspended cells' run ids in the header.
    if let Some(run_ids) = doc
        .get("header")
        .and_then(|h| h.get("session"))
        .and_then(|s| s.get("runIds"))
        .and_then(|v| v.as_array())
    {
        return run_ids.iter().any(|v| v.as_str() == Some(run_id));
    }
    let Some(records) = doc.get("records").and_then(|v| v.as_array()) else {
        return false;
    };
    let Some(pending_ref) = doc
        .get("roots")
        .and_then(|v| v.as_array())
        .and_then(|roots| roots.get(5))
        .and_then(|r| r.as_array())
    else {
        return false;
    };
    if pending_ref.first().and_then(|v| v.as_str()) != Some("r") {
        return false;
    }
    let Some(pending_idx) = pending_ref.get(1).and_then(|v| v.as_u64()) else {
        return false;
    };
    let Some(pending) = records.get(pending_idx as usize) else {
        return false;
    };
    if pending.get("t").and_then(|v| v.as_str()) != Some("Map") {
        return false;
    }
    let Some(entries) = pending.get("e").and_then(|v| v.as_array()) else {
        return false;
    };
    let mut cells_ref: Option<&serde_json::Value> = None;
    let mut i = 0;
    while i + 1 < entries.len() {
        if entries[i].as_str() == Some("cells") {
            cells_ref = Some(&entries[i + 1]);
            break;
        }
        i += 2;
    }
    let Some(cells_ref) = cells_ref.and_then(|v| v.as_array()) else {
        return false;
    };
    if cells_ref.first().and_then(|v| v.as_str()) != Some("r") {
        return false;
    }
    let Some(cells_idx) = cells_ref.get(1).and_then(|v| v.as_u64()) else {
        return false;
    };
    let Some(cells) = records.get(cells_idx as usize) else {
        return false;
    };
    if cells.get("t").and_then(|v| v.as_str()) != Some("Array") {
        return false;
    }
    let Some(items) = cells.get("v").and_then(|v| v.as_array()) else {
        return false;
    };
    for item_ref in items {
        let Some(item_ref) = item_ref.as_array() else {
            continue;
        };
        if item_ref.first().and_then(|v| v.as_str()) != Some("r") {
            continue;
        }
        let Some(item_idx) = item_ref.get(1).and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(item) = records.get(item_idx as usize) else {
            continue;
        };
        if item.get("t").and_then(|v| v.as_str()) != Some("Object") {
            continue;
        }
        let Some(item_entries) = item.get("e").and_then(|v| v.as_array()) else {
            continue;
        };
        let mut j = 0;
        while j + 1 < item_entries.len() {
            if item_entries[j].as_str() == Some("runId")
                && item_entries[j + 1].as_str() == Some(run_id)
            {
                return true;
            }
            j += 2;
        }
    }
    false
}

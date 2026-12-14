//! Projecting a legacy assistant message into a current `assistant` row: its content, snapshot and tokens.

use serde_json::{Map, Value, json};

use super::MessageRow;
use crate::v1_import::migrate::{migrate_error, migrate_tool, normalize_finish};
use crate::v1_import::transform::{Msg, OwnedOf, get_obj, get_str, make_row, ptype};

/// An assistant message becomes an `assistant` row, except a subtask's `task` call, which is dropped.
pub(super) fn project_assistant<'a>(
    messages: &[Msg],
    item: &Msg,
    owned: &[&Map<String, Value>],
    owned_of: OwnedOf<'_, 'a>,
) -> Option<MessageRow> {
    let a = &item.value;
    let parent_id = get_str(a, "parentID").unwrap_or("");
    let parent = messages.iter().find(|c| c.row.id == parent_id);
    let parent_parts = parent.map(|p| owned_of(&p.row.id));
    if parent_parts.is_some_and(|parts| parts.iter().any(|p| ptype(p) == "subtask"))
        && owned
            .iter()
            .any(|p| ptype(p) == "tool" && get_str(p, "tool") == Some("task"))
    {
        return None;
    }
    let content = assistant_content(owned, item.row.time_created);
    let snapshot = assistant_snapshot(owned);
    let finish = normalize_finish(get_str(a, "finish"));
    let mut data = Map::new();
    data.insert(
        "agent".into(),
        a.get("agent").cloned().unwrap_or(Value::Null),
    );
    data.insert(
        "model".into(),
        json!({
            "providerID": a.get("providerID").cloned().unwrap_or(Value::Null),
            "id": a.get("modelID").cloned().unwrap_or(Value::Null),
            "variant": a.get("variant").cloned().unwrap_or_else(|| "default".into()),
        }),
    );
    data.insert("content".into(), Value::Array(content));
    if let Some(snapshot) = snapshot {
        data.insert("snapshot".into(), snapshot);
    }
    if let Some(finish) = finish {
        data.insert("finish".into(), finish.into());
    }
    data.insert("cost".into(), a.get("cost").cloned().unwrap_or(Value::Null));
    data.insert("tokens".into(), assistant_tokens(a));
    if let Some(error) = get_obj(a, "error") {
        data.insert("error".into(), migrate_error(error));
    }
    let mut time = Map::new();
    time.insert("created".into(), item.row.time_created.into());
    if get_obj(a, "time").is_some_and(|t| t.contains_key("completed")) {
        time.insert("completed".into(), item.row.time_updated.into());
    }
    data.insert("time".into(), Value::Object(time));
    Some(make_row(item.row, item.row.id.clone(), "assistant", data))
}

/// The assistant row's text, reasoning and tool content, in part order.
fn assistant_content(owned: &[&Map<String, Value>], time_created: i64) -> Vec<Value> {
    let mut content: Vec<Value> = Vec::new();
    for p in owned.iter() {
        match ptype(p) {
            "text" => {
                let mut c = Map::new();
                c.insert("type".into(), "text".into());
                c.insert("text".into(), p.get("text").cloned().unwrap_or(Value::Null));
                if let Some(m) = p.get("metadata") {
                    c.insert("native".into(), m.clone());
                }
                content.push(Value::Object(c));
            }
            "reasoning" => {
                let mut c = Map::new();
                c.insert("type".into(), "reasoning".into());
                c.insert("text".into(), p.get("text").cloned().unwrap_or(Value::Null));
                if let Some(m) = p.get("metadata") {
                    c.insert("native".into(), m.clone());
                }
                let t = get_obj(p, "time");
                let mut time = Map::new();
                time.insert(
                    "created".into(),
                    t.and_then(|t| t.get("start"))
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                if let Some(end) = t.and_then(|t| t.get("end")) {
                    time.insert("completed".into(), end.clone());
                }
                c.insert("time".into(), Value::Object(time));
                content.push(Value::Object(c));
            }
            "tool" => content.push(migrate_tool(p, time_created)),
            _ => {}
        }
    }
    content
}

/// The assistant row's `snapshot` (start, end and patched files), when any of them is known.
fn assistant_snapshot(owned: &[&Map<String, Value>]) -> Option<Value> {
    // `a ?? b ?? c`: only a missing value falls through; an empty string stops the chain.
    let start: Option<&str> = owned
        .iter()
        .filter(|p| ptype(p) == "step-start")
        .filter_map(|p| get_str(p, "snapshot").filter(|s| !s.is_empty()))
        .next()
        .or_else(|| {
            owned
                .iter()
                .filter(|p| ptype(p) == "snapshot")
                .filter_map(|p| get_str(p, "snapshot"))
                .next()
        })
        .or_else(|| {
            owned
                .iter()
                .filter(|p| ptype(p) == "patch")
                .filter_map(|p| get_str(p, "hash"))
                .next()
        });
    let end: Option<&str> = owned
        .iter()
        .filter(|p| ptype(p) == "step-finish")
        .filter_map(|p| get_str(p, "snapshot").filter(|s| !s.is_empty()))
        .next_back();
    let mut snapshot_files: Vec<&str> = Vec::new();
    for p in owned.iter().filter(|p| ptype(p) == "patch") {
        for f in p
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(f) = f.as_str()
                && !snapshot_files.contains(&f)
            {
                snapshot_files.push(f);
            }
        }
    }
    let start = start.filter(|s| !s.is_empty());
    let end = end.filter(|s| !s.is_empty());
    if start.is_none() && end.is_none() && snapshot_files.is_empty() {
        return None;
    }
    let mut s = Map::new();
    if let Some(start) = start {
        s.insert("start".into(), start.into());
    }
    if let Some(end) = end {
        s.insert("end".into(), end.into());
    }
    if !snapshot_files.is_empty() {
        s.insert(
            "files".into(),
            snapshot_files.iter().map(|f| Value::from(*f)).collect(),
        );
    }
    Some(Value::Object(s))
}

/// The assistant row's `tokens`, copied from the V1 message.
fn assistant_tokens(a: &Map<String, Value>) -> Value {
    let tokens = get_obj(a, "tokens");
    let tk = |k: &str| {
        tokens
            .and_then(|t| t.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let cache = tokens.and_then(|t| get_obj(t, "cache"));
    let ck = |k: &str| cache.and_then(|c| c.get(k)).cloned().unwrap_or(Value::Null);
    json!({
        "input": tk("input"),
        "output": tk("output"),
        "reasoning": tk("reasoning"),
        "cache": {"read": ck("read"), "write": ck("write")},
    })
}

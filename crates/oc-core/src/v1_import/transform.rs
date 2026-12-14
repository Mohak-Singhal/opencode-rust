//! Transforming a legacy session's messages and parts into current rows.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::{
    MessageRow, SessionRow, SessionUpdate, SourceMessage, SourcePart, TransformResult, Warning,
    schema,
};
use crate::v1_import::js::{js_number, serialize_recent};
use crate::v1_import::migrate::{
    legacy_tool_notice, migrate_error, migrate_file, migrate_tool, normalize_finish, synthetic_id,
    unavailable_file,
};

// ---------------------------------------------------------------------------------------------------------------
// transformSession
// ---------------------------------------------------------------------------------------------------------------

pub(super) struct Msg<'a> {
    pub(super) row: &'a SourceMessage,
    pub(super) value: Map<String, Value>,
}

impl Msg<'_> {
    pub(super) fn role(&self) -> &str {
        self.value.get("role").and_then(Value::as_str).unwrap_or("")
    }
}

pub(super) struct Prt<'a> {
    pub(super) row: &'a SourcePart,
    pub(super) value: Map<String, Value>,
}

pub(super) fn ptype(p: &Map<String, Value>) -> &str {
    p.get("type").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn get_str<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

pub(super) fn get_bool(m: &Map<String, Value>, key: &str) -> bool {
    m.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn get_obj<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    m.get(key).and_then(Value::as_object)
}

pub(super) fn num_f64(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

pub(super) fn utf16_locale_cmp(a: &str, b: &str) -> Ordering {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = b.encode_utf16().collect();
    let r = oc_codemode::stdlib::string::locale_compare(&a, &b);
    if r < 0.0 {
        Ordering::Less
    } else if r > 0.0 {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// `transformSession`: V1 messages + parts → V2 `session_message` rows and the recomputed session columns.
/// Errors only where upstream throws (a malformed percent-encoded `data:` URL).
pub fn transform_session(
    session: &SessionRow,
    input_messages: &[SourceMessage],
    input_parts: &[SourcePart],
) -> Result<TransformResult, String> {
    let mut warnings = Vec::new();
    let mut messages: Vec<Msg> = Vec::new();
    for row in input_messages {
        let decoded = match serde_json::from_str::<Value>(&row.data) {
            Ok(Value::Object(mut value)) => {
                value.insert("id".into(), Value::from(row.id.clone()));
                value.insert("sessionID".into(), Value::from(row.session_id.clone()));
                if schema::info(&value) {
                    Some(value)
                } else {
                    None
                }
            }
            _ => None,
        };
        match decoded {
            Some(value) => messages.push(Msg { row, value }),
            None => warnings.push(Warning {
                reason: "invalid-message",
                session_id: session.id.clone(),
                message_id: Some(row.id.clone()),
                part_id: None,
                observed_type: None,
            }),
        }
    }
    messages.sort_by(|a, b| {
        a.row
            .time_created
            .cmp(&b.row.time_created)
            .then_with(|| utf16_locale_cmp(&a.row.id, &b.row.id))
    });
    let message_ids: HashSet<&str> = input_messages.iter().map(|m| m.id.as_str()).collect();
    let mut parts: Vec<Prt> = Vec::new();
    for row in input_parts {
        let parsed = serde_json::from_str::<Value>(&row.data).ok();
        let observed_type = match &parsed {
            Some(Value::Object(o)) => o.get("type").map(js_string_of),
            // `"type" in value` is also true for arrays/strings only when it is an object; JSON scalars are not.
            _ => None,
        };
        if !message_ids.contains(row.message_id.as_str()) {
            warnings.push(Warning {
                reason: "orphan-part",
                session_id: session.id.clone(),
                message_id: Some(row.message_id.clone()),
                part_id: Some(row.id.clone()),
                observed_type,
            });
            continue;
        }
        let decoded = match parsed {
            Some(Value::Object(mut value)) => {
                value.insert("id".into(), Value::from(row.id.clone()));
                value.insert("messageID".into(), Value::from(row.message_id.clone()));
                value.insert("sessionID".into(), Value::from(row.session_id.clone()));
                if schema::part(&value) {
                    Some(value)
                } else {
                    None
                }
            }
            _ => None,
        };
        match decoded {
            Some(value) => parts.push(Prt { row, value }),
            None => warnings.push(Warning {
                reason: "invalid-part",
                session_id: session.id.clone(),
                message_id: Some(row.message_id.clone()),
                part_id: Some(row.id.clone()),
                observed_type,
            }),
        }
    }
    parts.sort_by(|a, b| utf16_locale_cmp(&a.row.id, &b.row.id));
    let mut by_message: HashMap<&str, Vec<&Map<String, Value>>> = HashMap::new();
    for p in &parts {
        by_message
            .entry(p.row.message_id.as_str())
            .or_default()
            .push(&p.value);
    }
    let empty: Vec<&Map<String, Value>> = Vec::new();
    let owned_of = |id: &str| -> &Vec<&Map<String, Value>> { by_message.get(id).unwrap_or(&empty) };
    let mut paired: HashSet<String> = HashSet::new();
    let mut used: HashSet<String> = messages.iter().map(|m| m.row.id.clone()).collect();

    let mut projected: Vec<MessageRow> = Vec::new();
    for (index, item) in messages.iter().enumerate() {
        if paired.contains(&item.row.id) {
            continue;
        }
        let owned = owned_of(&item.row.id);
        if item.role() == "user" {
            if let Some(compaction) = owned.iter().find(|p| ptype(p) == "compaction") {
                let summary = messages.iter().find(|c| {
                    c.role() == "assistant"
                        && get_str(&c.value, "parentID") == Some(item.row.id.as_str())
                        && c.value.get("summary") == Some(&Value::Bool(true))
                });
                let Some(summary) = summary else { continue };
                paired.insert(summary.row.id.clone());
                let completed =
                    get_obj(&summary.value, "time").is_some_and(|t| t.contains_key("completed"));
                if summary.value.contains_key("error") || !completed {
                    continue;
                }
                let summary_text = owned_of(&summary.row.id)
                    .iter()
                    .filter(|p| ptype(p) == "text" && !get_str(p, "text").unwrap_or("").is_empty())
                    .map(|p| get_str(p, "text").unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let tail_index = get_str(compaction, "tail_start_id")
                    .and_then(|tail| messages.iter().position(|c| c.row.id == tail));
                let tail: &[Msg] = match tail_index {
                    Some(t) if t <= index => &messages[t..index],
                    _ => &[],
                };
                let mut data = Map::new();
                data.insert("status".into(), "completed".into());
                data.insert(
                    "reason".into(),
                    if get_bool(compaction, "auto") {
                        "auto"
                    } else {
                        "manual"
                    }
                    .into(),
                );
                data.insert("summary".into(), summary_text.into());
                // V1 kept these messages beside the summary; they replay as text, like compactions before v2.1.
                let recent = serialize_recent(tail, &owned_of);
                if !recent.is_empty() {
                    data.insert("metadata".into(), json!({ "recent": recent }));
                }
                data.insert("time".into(), json!({"created": item.row.time_created}));
                let mut row = make_row(item.row, item.row.id.clone(), "compaction", data);
                row.time_updated = item.row.time_updated.max(summary.row.time_updated);
                projected.push(row);
                continue;
            }
            let subtasks = owned.iter().filter(|p| ptype(p) == "subtask").count();
            let visible: Vec<&&Map<String, Value>> = owned
                .iter()
                .filter(|p| ptype(p) == "text" && !get_bool(p, "ignored"))
                .collect();
            let files: Vec<&&Map<String, Value>> =
                owned.iter().filter(|p| ptype(p) == "file").collect();
            let agents: Vec<&&Map<String, Value>> =
                owned.iter().filter(|p| ptype(p) == "agent").collect();
            if subtasks > 0 && visible.is_empty() && files.is_empty() && agents.is_empty() {
                continue;
            }
            let ordinary = visible.iter().filter(|p| !get_bool(p, "synthetic")).count();
            let synthetic: Vec<&str> = visible
                .iter()
                .filter(|p| get_bool(p, "synthetic"))
                .map(|p| get_str(p, "text").unwrap_or(""))
                .collect();
            let mut attachments: Vec<Value> = Vec::new();
            for f in &files {
                attachments.extend(migrate_file(f)?);
            }
            let unavailable = files
                .iter()
                .filter(|p| !get_str(p, "url").unwrap_or("").starts_with("data:"))
                .count();
            let text = owned
                .iter()
                .filter_map(|p| match ptype(p) {
                    "text" if !get_bool(p, "ignored") && !get_bool(p, "synthetic") => {
                        Some(get_str(p, "text").unwrap_or("").to_string())
                    }
                    "file" if !get_str(p, "url").unwrap_or("").starts_with("data:") => {
                        Some(unavailable_file(p))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            let agent_attachments: Vec<Value> = agents
                .iter()
                .map(|p| {
                    let mut a = Map::new();
                    a.insert("name".into(), p.get("name").cloned().unwrap_or(Value::Null));
                    if let Some(source) = get_obj(p, "source") {
                        a.insert(
                            "mention".into(),
                            json!({
                                "text": source.get("value").cloned().unwrap_or(Value::Null),
                                "start": source.get("start").cloned().unwrap_or(Value::Null),
                                "end": source.get("end").cloned().unwrap_or(Value::Null),
                            }),
                        );
                    }
                    Value::Object(a)
                })
                .collect();
            let time = json!({"created": item.row.time_created});
            if ordinary == 0
                && unavailable == 0
                && !synthetic.is_empty()
                && attachments.is_empty()
                && agent_attachments.is_empty()
            {
                let mut data = Map::new();
                data.insert("text".into(), synthetic.join("\n\n").into());
                data.insert("time".into(), time);
                projected.push(make_row(item.row, item.row.id.clone(), "synthetic", data));
                continue;
            }
            let mut data = Map::new();
            data.insert("text".into(), text.into());
            if !attachments.is_empty() {
                data.insert("files".into(), Value::Array(attachments));
            }
            if !agent_attachments.is_empty() {
                data.insert("agents".into(), Value::Array(agent_attachments));
            }
            data.insert("time".into(), time.clone());
            projected.push(make_row(item.row, item.row.id.clone(), "user", data));
            if !synthetic.is_empty() {
                let mut data = Map::new();
                data.insert("text".into(), synthetic.join("\n\n").into());
                data.insert("time".into(), time);
                let id = synthetic_id(&item.row.id, &mut used);
                projected.push(make_row(item.row, id, "synthetic", data));
            }
            continue;
        }
        if item.role() != "assistant" {
            continue;
        }
        let a = &item.value;
        let parent_id = get_str(a, "parentID").unwrap_or("");
        let parent = messages.iter().find(|c| c.row.id == parent_id);
        let parent_parts = parent.map(|p| owned_of(&p.row.id)).unwrap_or(&empty);
        if parent_parts.iter().any(|p| ptype(p) == "subtask")
            && owned
                .iter()
                .any(|p| ptype(p) == "tool" && get_str(p, "tool") == Some("task"))
        {
            continue;
        }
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
                "tool" => content.push(migrate_tool(p, item.row.time_created)),
                _ => {}
            }
        }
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
        if start.is_some() || end.is_some() || !snapshot_files.is_empty() {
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
            data.insert("snapshot".into(), Value::Object(s));
        }
        if let Some(finish) = finish {
            data.insert("finish".into(), finish.into());
        }
        data.insert("cost".into(), a.get("cost").cloned().unwrap_or(Value::Null));
        let tokens = get_obj(a, "tokens");
        let tk = |k: &str| {
            tokens
                .and_then(|t| t.get(k))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let cache = tokens.and_then(|t| get_obj(t, "cache"));
        let ck = |k: &str| cache.and_then(|c| c.get(k)).cloned().unwrap_or(Value::Null);
        data.insert(
            "tokens".into(),
            json!({
                "input": tk("input"),
                "output": tk("output"),
                "reasoning": tk("reasoning"),
                "cache": {"read": ck("read"), "write": ck("write")},
            }),
        );
        if let Some(error) = get_obj(a, "error") {
            data.insert("error".into(), migrate_error(error));
        }
        let mut time = Map::new();
        time.insert("created".into(), item.row.time_created.into());
        if get_obj(a, "time").is_some_and(|t| t.contains_key("completed")) {
            time.insert("completed".into(), item.row.time_updated.into());
        }
        data.insert("time".into(), Value::Object(time));
        projected.push(make_row(item.row, item.row.id.clone(), "assistant", data));
    }
    for (seq, m) in projected.iter_mut().enumerate() {
        m.seq = seq as i64;
    }
    let mut migrated = projected;
    if let Some(last) = migrated.last().cloned()
        && let Some(notice) = legacy_tool_notice(&migrated)
    {
        let mut data = Map::new();
        data.insert("text".into(), notice.into());
        data.insert("time".into(), json!({"created": last.time_created}));
        let seq = migrated.len() as i64;
        migrated.push(MessageRow {
            id: synthetic_id(&last.id, &mut used),
            session_id: last.session_id.clone(),
            r#type: "system".into(),
            seq,
            time_created: last.time_created,
            time_updated: last.time_updated,
            data: Value::Object(data),
        });
    }
    let assistants: Vec<&Map<String, Value>> = messages
        .iter()
        .filter(|m| m.role() == "assistant")
        .map(|m| &m.value)
        .collect();
    let latest_user = messages.iter().rev().find(|m| {
        if m.role() != "user" {
            return false;
        }
        let owned = owned_of(&m.row.id);
        if owned.iter().any(|p| ptype(p) == "compaction") {
            return false;
        }
        !owned.iter().any(|p| ptype(p) == "subtask") || !owned.iter().all(|p| ptype(p) == "subtask")
    });
    let agent = session.agent.clone().or_else(|| {
        latest_user
            .and_then(|u| get_str(&u.value, "agent"))
            .map(str::to_string)
    });
    let model = match &session.model {
        Some(m) if !m.is_null() => Some(m.clone()),
        _ => latest_user.map(|u| {
            let model = get_obj(&u.value, "model");
            let f = |k: &str| model.and_then(|m| m.get(k)).cloned();
            json!({
                "id": f("modelID").unwrap_or(Value::Null),
                "providerID": f("providerID").unwrap_or(Value::Null),
                "variant": f("variant").unwrap_or_else(|| "default".into()),
            })
        }),
    };
    let sum = |f: &dyn Fn(&Map<String, Value>) -> f64| {
        assistants.iter().fold(0.0, |total, a| total + f(a))
    };
    let token =
        |a: &Map<String, Value>, k: &str| num_f64(get_obj(a, "tokens").and_then(|t| t.get(k)));
    let cache = |a: &Map<String, Value>, k: &str| {
        num_f64(
            get_obj(a, "tokens")
                .and_then(|t| get_obj(t, "cache"))
                .and_then(|c| c.get(k)),
        )
    };
    let session_update = SessionUpdate {
        agent,
        model,
        cost: sum(&|a| num_f64(a.get("cost"))),
        tokens_input: sum(&|a| token(a, "input")),
        tokens_output: sum(&|a| token(a, "output")),
        tokens_reasoning: sum(&|a| token(a, "reasoning")),
        tokens_cache_read: sum(&|a| cache(a, "read")),
        tokens_cache_write: sum(&|a| cache(a, "write")),
    };
    let watermark = migrated.len() as i64 - 1;
    Ok(TransformResult {
        messages: migrated,
        session: session_update,
        watermark,
        warnings,
    })
}

/// `String(value)` for the warning's observed type.
pub(super) fn js_string_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number(n),
        Value::Array(_) => "[array]".into(),
        Value::Object(_) => "[object Object]".into(),
    }
}

pub(super) fn make_row(
    source: &SourceMessage,
    id: String,
    ty: &str,
    data: Map<String, Value>,
) -> MessageRow {
    MessageRow {
        id,
        session_id: source.session_id.clone(),
        r#type: ty.into(),
        seq: 0,
        time_created: source.time_created,
        time_updated: source.time_updated,
        data: Value::Object(data),
    }
}

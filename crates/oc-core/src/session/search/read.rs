//! Session message reads: directional history with cursor exclusion and
//! compaction-preserving formatting (split from `search` for size).

use serde_json::{Map, Value, json};

use oc_schema::message::Message;
use oc_storage::Database;

use rusqlite::OptionalExtension;

use super::{positive, sql_error, stored_message, summary, timestamp, window};

fn row_id(message: &Message) -> String {
    message.id().to_owned()
}
fn nonempty_field(obj: &mut Map<String, Value>, key: &str, text: &str) {
    if !text.is_empty() {
        obj.insert(key.into(), json!(text));
    }
}
fn content_text(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            if p["type"] == "text" {
                p["text"].as_str().unwrap_or("").to_owned()
            } else {
                format!(
                    "[file: {}]",
                    p["name"]
                        .as_str()
                        .or_else(|| p["mime"].as_str())
                        .unwrap_or("undefined")
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn format_read(message: &Message, full: bool) -> Value {
    let value = serde_json::to_value(message).unwrap_or(Value::Null);
    let kind = value["type"].as_str().unwrap_or("");
    let mut out = Map::new();
    out.insert("messageID".into(), json!(message.id()));
    out.insert("type".into(), json!(kind));
    out.insert(
        "time".into(),
        json!(timestamp(value["time"]["created"].as_u64().unwrap_or(0))),
    );
    match kind {
        "user" | "synthetic" | "system" | "skill" => {
            nonempty_field(&mut out, "text", value["text"].as_str().unwrap_or(""))
        }
        "compaction" => {
            let raw = match value["status"].as_str().unwrap_or("") {
                "completed" => value["summary"].as_str().unwrap_or(""),
                "failed" => value["error"]["message"].as_str().unwrap_or(""),
                _ => "(compaction running)",
            };
            nonempty_field(&mut out, "text", raw);
        }
        "shell" => {
            let command = value["command"].as_str().unwrap_or("");
            let mut text = format!("$ {command}");
            if full
                && let Some(output) = value["output"]["output"].as_str().filter(|x| !x.is_empty())
            {
                text.push('\n');
                text.push_str(output);
            }
            nonempty_field(&mut out, "text", &text);
        }
        "assistant" => {
            let parts = value["content"].as_array().cloned().unwrap_or_default();
            let text = parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            nonempty_field(&mut out, "text", &text);
            let mut calls = vec![];
            for part in parts.iter().filter(|p| p["type"] == "tool") {
                let name = part["name"].as_str().unwrap_or("");
                let state = &part["state"];
                let status = state["status"].as_str().unwrap_or("");
                let raw = if status == "streaming" {
                    state["input"].as_str().unwrap_or("").to_owned()
                } else {
                    state["input"].to_string()
                };
                if full {
                    let mut call = Map::new();
                    call.insert("name".into(), json!(name));
                    call.insert("status".into(), json!(status));
                    nonempty_field(&mut call, "input", &raw);
                    if status == "completed" {
                        nonempty_field(&mut call, "output", &content_text(&state["content"]));
                    }
                    if status == "error" {
                        nonempty_field(
                            &mut call,
                            "error",
                            state["error"]["message"].as_str().unwrap_or(""),
                        );
                        if state.get("content").is_some() {
                            nonempty_field(&mut call, "output", &content_text(&state["content"]));
                        }
                    }
                    calls.push(Value::Object(call));
                } else {
                    let cap = if raw.chars().count() > 120 {
                        format!(
                            "{}… [{} more chars]",
                            raw.chars().take(120).collect::<String>(),
                            raw.chars().count() - 120
                        )
                    } else {
                        raw
                    };
                    calls.push(json!(format!(
                        "{}({}){}",
                        name,
                        cap,
                        if status == "error" { " → error" } else { "" }
                    )));
                }
            }
            if !calls.is_empty() {
                out.insert("calls".into(), json!(calls));
            }
        }
        _ => {}
    }
    Value::Object(out)
}

/// v2.4.2 directional history with cursor exclusion and compaction-preserving reads.
pub fn read(db: &Database, input: &Value) -> Result<Value, String> {
    let session = input.get("sessionID").and_then(Value::as_str).unwrap_or("");
    let info = db
        .session_get(session)
        .map_err(sql_error)?
        .ok_or_else(|| format!("Session not found: {session}"))?;
    let anchor = input.get("messageID").and_then(Value::as_str);
    let anchor_row: Option<(i64, String)> = if let Some(id) = anchor {
        let r: Option<(i64, String)> = db
            .with(|c| {
                c.query_row(
                    "SELECT seq,id FROM session_message WHERE session_id=? AND id=?",
                    [session, id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            })
            .map_err(sql_error)?;
        if r.is_none() {
            return Err(format!("Message {id} not found in session {session}"));
        }
        r
    } else {
        None
    };
    let limit = positive(input, "limit", 7, 50) as usize;
    let direction = input
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("around");
    let full = input.get("full") == Some(&Value::Bool(true));
    let (rows, older, newer): (Vec<(i64, Message)>, Option<String>, Option<String>);
    if direction == "around"
        && let Some((seq, _)) = anchor_row.as_ref()
    {
        let before_count = (limit - 1) / 2;
        let after_count = limit - 1 - before_count;
        let before = window(db, session, Some(*seq), None, false, before_count + 1, full)?;
        let after = window(db, session, None, Some(*seq), true, after_count + 1, full)?;
        let anchor_id = anchor.unwrap_or("");
        let anchor_message = stored_message(db, anchor_id);
        let mut page = before
            .iter()
            .take(before_count)
            .cloned()
            .collect::<Vec<_>>();
        page.reverse();
        if let Some(m) = anchor_message {
            page.push((*seq, m));
        }
        page.extend(after.iter().take(after_count).cloned());
        older = (before.len() > before_count)
            .then(|| page.first().map(|(_, m)| row_id(m)))
            .flatten();
        newer = (after.len() > after_count)
            .then(|| page.last().map(|(_, m)| row_id(m)))
            .flatten();
        rows = page;
    } else if direction == "after" {
        let found = window(
            db,
            session,
            None,
            anchor_row.as_ref().map(|r| r.0),
            true,
            limit + 1,
            full,
        )?;
        let page = found.iter().take(limit).cloned().collect::<Vec<_>>();
        older = anchor_row.as_ref().map(|(_, id)| {
            page.first()
                .map(|(_, m)| row_id(m))
                .unwrap_or_else(|| id.clone())
        });
        newer = if found.len() > limit {
            page.last().map(|(_, m)| row_id(m))
        } else {
            None
        };
        rows = page;
    } else {
        let found = window(
            db,
            session,
            anchor_row.as_ref().map(|r| r.0),
            None,
            false,
            limit + 1,
            full,
        )?;
        let mut page = found.iter().take(limit).cloned().collect::<Vec<_>>();
        page.reverse();
        older = if found.len() > limit {
            page.first().map(|(_, m)| row_id(m))
        } else {
            None
        };
        newer = anchor_row.as_ref().map(|(_, id)| {
            page.last()
                .map(|(_, m)| row_id(m))
                .unwrap_or_else(|| id.clone())
        });
        rows = page;
    }
    let mut result = json!({"session":summary(&info),"messages":rows.iter().map(|(_,m)|format_read(m,full)).collect::<Vec<_>>()});
    if let Some(older) = older {
        result["older"] = json!(older)
    }
    if let Some(newer) = newer {
        result["newer"] = json!(newer)
    }
    Ok(result)
}

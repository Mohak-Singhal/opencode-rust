//! SQLite-backed `SessionSearch.search/read` from OpenCode TypeScript v2.4.2.
//! The underlying FTS5 projection and nine triggers are generated unchanged from its
//! `session/search-index.ts` source; the fallback text layout supports macOS SQLite.

use chrono::{DateTime, Utc};
use oc_schema::Message;
use oc_storage::Database;
use rusqlite::types::Value as Sql;
use rusqlite::{OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const SOURCE: &str = include_str!("../assets/session_search_source.sql");
const INIT: &str = include_str!("../assets/session_search_init.sql");
const TRIGGERS: &str = include_str!("../assets/session_search_triggers.sql");
const INDEX_UNAVAILABLE: &str = "Session search index is unavailable.";

fn sql_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Creates the same SQLite FTS5 view, tokenizer and live triggers as the pinned upstream.
/// If the index was already built (including by TS, perhaps in compact layout), leave it untouched.
/// The FTS index is built only when the `sqlite_fts` flag exposes session search; it does
/// not mutate databases merely because an `opencode-rs` process starts.
pub fn ensure_index(db: &Database) -> Result<(), String> {
    db.with(|c| {
        let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='session_search' AND type='table')", [], |r| r.get(0))?;
        if exists { return Ok(()); }
        c.execute_batch("BEGIN IMMEDIATE")?;
        let result: rusqlite::Result<()> = (|| {
            c.execute_batch(INIT)?;
            c.execute_batch(SOURCE)?;
            c.execute_batch(TRIGGERS)?;
            c.execute_batch("INSERT INTO session_search_document (source_id,session_id,title,summary,user_text,assistant_text) SELECT source_id,session_id,title,summary,user_text,assistant_text FROM session_search_source")?;
            Ok(())
        })();
        match result {
            Ok(()) => c.execute_batch("COMMIT"),
            Err(error) => { let _ = c.execute_batch("ROLLBACK"); Err(error) }
        }
    }).map_err(sql_error)
}

fn timestamp(ms: u64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms as i64)
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn summary(info: &oc_schema::types::SessionInfo) -> Value {
    let mut out = json!({
        "sessionID": info.id, "title": info.title.as_deref().filter(|s| !s.is_empty()).unwrap_or("(untitled)"),
        "directory": info.location.directory, "created": timestamp(info.time.created), "updated": timestamp(info.time.updated),
    });
    if let Some(parent) = &info.parent_id {
        out["parentID"] = json!(parent);
    }
    out
}

fn normalize_dir(dir: &str) -> String {
    let v = dir.trim().replace('\\', "/");
    let v = v.trim_end_matches('/');
    if v.is_empty() {
        "/".to_owned()
    } else {
        v.to_owned()
    }
}
fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
fn positive(input: &Value, key: &str, default: i64, max: i64) -> i64 {
    input
        .get(key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
        .clamp(1, max)
}

/// WHERE clause from `sessionConditions`. `sessionID` takes precedence over project and
/// defaults to including subagents in both queried and exact-session searches.
fn filters(input: &Value, project: &str, query: bool) -> (String, Vec<Sql>) {
    let mut terms = vec![];
    let mut params = vec![];
    if let Some(id) = input.get("sessionID").and_then(Value::as_str) {
        terms.push("s.id = ?".to_owned());
        params.push(Sql::Text(id.to_owned()));
    } else if input.get("scope").and_then(Value::as_str) != Some("all") {
        terms.push("s.project_id = ?".to_owned());
        params.push(Sql::Text(project.to_owned()));
    }
    if let Some(dir) = input.get("directory").and_then(Value::as_str) {
        let dir = normalize_dir(dir);
        let like = if dir == "/" {
            "/%".to_owned()
        } else {
            format!("{}/%", escape_like(&dir))
        };
        terms.push("(s.directory = ? OR s.directory LIKE ? ESCAPE '\\')".to_owned());
        params.extend([Sql::Text(dir), Sql::Text(like)]);
    }
    let has_session = input.get("sessionID").is_some();
    if !has_session && input.get("subagents").and_then(Value::as_bool) != Some(true) && !query {
        terms.push("s.parent_id IS NULL".to_owned());
    }
    (
        if terms.is_empty() {
            String::new()
        } else {
            format!(" AND {}", terms.join(" AND "))
        },
        params,
    )
}

pub fn search(db: &Database, input: &Value, project: &str) -> Result<Value, String> {
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return list_sessions(db, input, project);
    }
    search_index(db, input, project, query)
}

fn list_sessions(db: &Database, input: &Value, project: &str) -> Result<Value, String> {
    let limit = positive(input, "limit", 20, 100);
    let offset = input
        .get("offset")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let (where_clause, mut args) = filters(input, project, false);
    let sql = format!(
        "SELECT s.id FROM session_v2 s WHERE 1=1{where_clause} ORDER BY s.time_updated DESC, s.id DESC LIMIT ? OFFSET ?"
    );
    args.push(Sql::Integer(limit + 1));
    args.push(Sql::Integer(offset));
    let ids: Vec<String> = db
        .with(|c| {
            let mut statement = c.prepare(&sql)?;
            statement
                .query_map(params_from_iter(args.iter()), |r| r.get(0))?
                .collect()
        })
        .map_err(sql_error)?;
    let data: Vec<Value> = ids
        .iter()
        .take(limit as usize)
        .filter_map(|id| db.session_get(id).ok().flatten().map(|s| summary(&s)))
        .collect();
    Ok(
        json!({"sessions":data,"next": if ids.len() > limit as usize {Some(offset + limit)} else {None}}),
    )
}

const FOLDS: &[(&str, &str)] = &[
    ("đ", "d"),
    ("Đ", "D"),
    ("ð", "d"),
    ("Ð", "D"),
    ("ł", "l"),
    ("Ł", "L"),
    ("ø", "o"),
    ("Ø", "O"),
    ("ħ", "h"),
    ("Ħ", "H"),
    ("ı", "i"),
    ("ŋ", "n"),
    ("Ŋ", "N"),
    ("ß", "ss"),
    ("æ", "ae"),
    ("Æ", "AE"),
    ("œ", "oe"),
    ("Œ", "OE"),
    ("þ", "th"),
    ("Þ", "TH"),
];
fn fold(input: &str) -> String {
    let mut t = input.to_string();
    for (from, to) in FOLDS {
        t = t.replace(from, to);
    }
    t
}
fn fallback_query(folded: &str) -> Option<String> {
    let parts: Vec<String> = folded
        .split_whitespace()
        .filter_map(|part| {
            let cleaned = part.replace('"', "");
            cleaned
                .chars()
                .any(char::is_alphanumeric)
                .then(|| format!("\"{}\"", cleaned))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}
fn fts_syntax(input: &str) -> bool {
    input.contains(['"', '*'])
        || input
            .split_whitespace()
            .any(|word| matches!(word, "AND" | "OR" | "NOT"))
}
fn snippet(text: &str, query: &str) -> String {
    let folded = fold(text).to_lowercase();
    let terms: Vec<String> = fold(query)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty() && !matches!(*x, "and" | "or" | "not"))
        .map(|x| x.to_lowercase())
        .collect();
    let index = terms
        .iter()
        .filter_map(|term| folded.find(term))
        .next()
        .unwrap_or(0);
    // TS computes character windows; byte boundaries are used here but always corrected before slicing.
    let mut start = index.saturating_sub(120);
    let mut end = (index + 120).min(text.len());
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let collapsed = text[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        collapsed,
        if end < text.len() { "…" } else { "" }
    )
}
fn stored_message(db: &Database, id: &str) -> Option<Message> {
    let row: Option<(String, String, String)> = db
        .with(|c| {
            let mut stmt = c.prepare("SELECT id,type,data FROM session_message WHERE id = ?")?;
            let mut item: Option<(String, String, String)> = stmt
                .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            if let Some(ref mut msg) = item {
                oc_storage::stored::restore(c, std::slice::from_mut(msg))?;
            }
            Ok(item)
        })
        .ok()
        .flatten();
    row.and_then(|(id, kind, data)| Message::from_row(&id, &kind, &data).ok())
}
fn indexed_text(message: &Value) -> String {
    match message.get("type").and_then(Value::as_str).unwrap_or("") {
        "user" => message["text"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(65536)
            .collect(),
        "compaction" if message["status"] == "completed" => message["summary"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(65536)
            .collect(),
        "assistant" => message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .filter(|p| !p.trim().is_empty())
            .map(|p| p.chars().take(65536).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n\n")
            .chars()
            .take(65536)
            .collect(),
        _ => String::new(),
    }
}
fn search_hits(
    db: &Database,
    expression: &str,
    where_clause: &str,
    filters: &[Sql],
    hit_limit: i64,
) -> Result<Vec<(String, String)>, String> {
    let sql = format!(
        "SELECT d.source_id,d.session_id FROM session_search JOIN session_search_document d ON d.id = session_search.rowid JOIN session_v2 s ON s.id=d.session_id WHERE session_search MATCH ?{where_clause} ORDER BY bm25(session_search,3.0,2.0,1.5,1.0) LIMIT ?"
    );
    let mut args = vec![Sql::Text(expression.to_owned())];
    args.extend_from_slice(filters);
    args.push(Sql::Integer(hit_limit));
    db.with(|c| {
        let mut stmt = c.prepare(&sql)?;
        stmt.query_map(params_from_iter(args.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect()
    })
    .map_err(sql_error)
}
fn search_index(db: &Database, input: &Value, project: &str, query: &str) -> Result<Value, String> {
    let folded = fold(query);
    let Some(fallback) = fallback_query(&folded) else {
        return Ok(json!({"results":[]}));
    };
    ensure_index(db)?;
    let limit = positive(input, "limit", 5, 20);
    let hit_limit = (limit * 20).clamp(100, 400);
    let (where_clause, filters) = filters(input, project, true);
    let raw = if fts_syntax(&folded) {
        folded.as_str()
    } else {
        fallback.as_str()
    };
    let hits = match search_hits(db, raw, &where_clause, &filters, hit_limit) {
        Ok(hits) => hits,
        Err(_) if raw != fallback => search_hits(db, &fallback, &where_clause, &filters, hit_limit)
            .map_err(|_| INDEX_UNAVAILABLE.to_string())?,
        Err(_) => return Err(INDEX_UNAVAILABLE.into()),
    };
    let mut order = vec![];
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (source, session) in hits {
        if let Some(entry) = grouped.get_mut(&session) {
            if entry.len() < 3 && !entry.contains(&source) {
                entry.push(source)
            }
        } else if grouped.len() < limit as usize {
            order.push(session.clone());
            grouped.insert(session, vec![source]);
        }
    }
    let mut results = vec![];
    for session in order {
        let Some(info) = db.session_get(&session).ok().flatten() else {
            continue;
        };
        let mut matches = vec![];
        for source in grouped.remove(&session).unwrap_or_default() {
            if source == session {
                if let Some(title) = info.title.as_deref().filter(|t| !t.is_empty()) {
                    matches.push(json!({"type":"title","time":timestamp(info.time.created),"snippet":snippet(title,query)}));
                }
                continue;
            }
            let Some(message) = stored_message(db, &source) else {
                continue;
            };
            let value = serde_json::to_value(&message).unwrap_or(Value::Null);
            let text = indexed_text(&value);
            if text.is_empty() {
                continue;
            }
            matches.push(json!({"messageID":source,"type":value["type"],"time":timestamp(value["time"]["created"].as_u64().unwrap_or(0)),"snippet":snippet(&text,query)}));
        }
        if !matches.is_empty() {
            let mut summary = summary(&info);
            summary["matches"] = json!(matches);
            results.push(summary);
        }
    }
    Ok(json!({"results": results}))
}

/// A row in session history, without eagerly decoding large file blobs.
fn window(
    db: &Database,
    session: &str,
    before: Option<i64>,
    after: Option<i64>,
    asc: bool,
    count: usize,
    full: bool,
) -> Result<Vec<(i64, Message)>, String> {
    let direction = if asc { "ASC" } else { "DESC" };
    let allowed = if full {
        "'user','assistant','compaction','shell','synthetic','skill','system'"
    } else {
        "'user','assistant','compaction','shell','synthetic','skill'"
    };
    let sql = format!(
        "SELECT seq,id,type,data FROM session_message WHERE session_id=?1 AND type IN ({allowed}) AND (?2 IS NULL OR seq < ?2) AND (?3 IS NULL OR seq > ?3) ORDER BY seq {direction} LIMIT ?4"
    );
    let mut rows: Vec<(i64, String, String, String)> = db
        .with(|c| {
            let mut stmt = c.prepare(&sql)?;
            let mut rows: Vec<(i64, String, String, String)> = stmt
                .query_map(params![session, before, after, count as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            oc_storage::stored::restore(c, &mut rows)?;
            Ok(rows)
        })
        .map_err(sql_error)?;
    Ok(rows
        .drain(..)
        .filter_map(|(seq, id, kind, data)| {
            Message::from_row(&id, &kind, &data).ok().map(|m| (seq, m))
        })
        .collect())
}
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
            if full {
                if let Some(output) = value["output"]["output"].as_str().filter(|x| !x.is_empty()) {
                    text.push('\n');
                    text.push_str(output);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_and_triggers_from_the_pinned_v2_4_2_projection() {
        assert!(SOURCE.contains("CREATE VIEW session_search_source AS"));
        assert!(SOURCE.contains("porter") == false); // tokenizer belongs to the FTS table, not projection
        assert!(INIT.contains("porter unicode61 remove_diacritics 2"));
        assert_eq!(
            TRIGGERS.matches("CREATE TRIGGER session_search_").count(),
            9
        );
        assert_eq!(fold("hóa đơn đ Ł œ"), "hóa dơn d L oe");
    }
    /// Session creation and messages use the actual v2.4.2-migrated in-memory database,
    /// rather than a loose SQL stub, so the FTS triggers and paging operate on production schema.
    #[test]
    fn live_sqlite_index_and_history_cursor_without_network() {
        use oc_schema::event::SessionEvent;
        use oc_schema::types::LocationRef;
        use oc_storage::projector::Committing;
        let db = Database::memory().unwrap();
        db.with(|c| c.execute(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('fts_project', '/', 0, 0, '[]')",
            []
        )).unwrap();
        let event = SessionEvent::Created {
            session_id: "ses_fts_test".into(),
            project_id: "fts_project".into(),
            location: LocationRef {
                directory: "/test/search".into(),
                workspace_id: None,
            },
            subpath: None,
            parent_id: None,
            slug: "fts".into(),
            title: Some("Catalyst research".into()),
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            version: "test".into(),
        };
        db.commit_session_event(Committing {
            id: "evt_fts1",
            created: 1000,
            metadata: None,
            event: &event,
            media: false,
            part_rows: false,
        })
        .unwrap();
        for (idx, text) in [
            (1, "Hóa đơn report"),
            (2, "Initial task"),
            (3, "Third passage"),
            (4, "Fourth passage"),
            (5, "Fifth passage"),
        ] {
            db.with(|c| c.execute(
                "INSERT INTO session_message (id,session_id,type,seq,time_created,time_updated,data) VALUES (?,?, 'user',?,?,?,?)",
                rusqlite::params![format!("msg_fts{idx}"),"ses_fts_test",idx,1000+idx,1000+idx,json!({"time":{"created":1000+idx},"text":text}).to_string()]
            )).unwrap();
        }
        let listed = search(&db, &json!({}), "fts_project").unwrap();
        assert_eq!(listed["sessions"][0]["sessionID"], "ses_fts_test");
        let by_title = search(&db, &json!({"query":"catalyst"}), "fts_project").unwrap();
        assert_eq!(by_title["results"][0]["matches"][0]["type"], "title");
        let accented = search(&db, &json!({"query":"Hoa"}), "fts_project").unwrap();
        assert_eq!(
            accented["results"][0]["matches"][0]["messageID"],
            "msg_fts1"
        );
        let first = read(
            &db,
            &json!({"sessionID":"ses_fts_test","direction":"after","limit":2}),
        )
        .unwrap();
        assert_eq!(first["messages"].as_array().unwrap().len(), 2);
        assert_eq!(first["messages"][0]["messageID"], "msg_fts1");
        let cursor = first["newer"].as_str().unwrap();
        let second = read(
            &db,
            &json!({"sessionID":"ses_fts_test","direction":"after","limit":2,"messageID":cursor}),
        )
        .unwrap();
        assert_eq!(second["messages"][0]["messageID"], "msg_fts3");
        assert!(
            read(
                &db,
                &json!({"sessionID":"ses_fts_test","messageID":"msg_missing"})
            )
            .is_err()
        );
        assert!(read(&db, &json!({"sessionID":"ses_missing"})).is_err());
        db.with(|c| {
            c.execute(
                "UPDATE session_v2 SET title='Newspaper' WHERE id='ses_fts_test'",
                [],
            )
        })
        .unwrap();
        assert_eq!(
            search(&db, &json!({"query":"newspaper"}), "fts_project").unwrap()["results"][0]["matches"]
                [0]["type"],
            "title"
        );
        db.with(|c| c.execute("DELETE FROM session_message WHERE id='msg_fts1'", []))
            .unwrap();
        assert_eq!(
            search(&db, &json!({"query":"Hoa"}), "fts_project").unwrap()["results"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn directory_and_query_helpers() {
        assert_eq!(normalize_dir("/root/"), "/root");
        assert_eq!(escape_like("a%b_c"), "a\\%b\\_c");
        assert_eq!(
            fallback_query("some name"),
            Some("\"some\" OR \"name\"".into())
        );
        assert!(fts_syntax("foo AND bar"));
    }
}

//! Collecting child sessions and background commands to mention in a summary.

use std::collections::HashSet;

use oc_tools::host::JobRecovery;
use serde_json::{Value, json};

pub(super) const COMPACTION_SUBAGENTS_MAX_IDLE: usize = 10;

pub(super) const COMPACTION_SUBAGENTS_MAX: usize = 20;

pub(super) const COMPACTION_SUBAGENT_TITLE_MAX: usize = 120;

pub(super) const COMPACTION_BACKGROUND_MAX: usize = 20;

pub(super) const COMPACTION_BACKGROUND_COMMAND_MAX: usize = 200;

pub(super) fn clean_one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn truncate_chars(value: &str, max: usize) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= max {
        return value.to_string();
    }
    chars[..max.saturating_sub(1)].iter().collect::<String>() + "…"
}

pub(super) fn direct_child(app: &crate::app::App, from: &str, root: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let mut current = from.to_string();
    while current != root && seen.insert(current.clone()) {
        let parent = app.db.session_get(&current).ok().flatten()?.parent_id?;
        if parent == root {
            return Some(current);
        }
        current = parent;
    }
    None
}

/// `SessionCompactionSubagents.collect`: snapshot direct non-archived children when the checkpoint lands.
pub(super) fn collect_compaction_subagents(app: &crate::app::App, session_id: &str) -> Vec<Value> {
    let children: Vec<String> = app.db.with(|c| {
        let mut q = c.prepare(
            "SELECT id FROM session_v2 WHERE parent_id = ? AND time_archived IS NULL ORDER BY time_updated DESC, id DESC",
        )?;

        q.query_map([session_id], |r| r.get(0))?.collect()
    }).unwrap_or_default();
    if children.is_empty() {
        return vec![];
    }

    // Pinned v2.4.2 `SessionCompactionSubagents.collect` calls `SessionBackground.outstanding`
    // without the optional `active` set; `isBusy(child)` separately covers in-flight sessions.
    let outstanding = crate::job::outstanding(app, session_id, &[]);
    let mut working = HashSet::new();
    let mut delegated = HashSet::new();
    for item in &outstanding {
        let kind = item.get("kind").and_then(Value::as_str);
        let from = if kind == Some("subagent") {
            if let Some(child) = item.get("childSessionID").and_then(Value::as_str) {
                delegated.insert(child.to_string());
                child
            } else {
                continue;
            }
        } else if let Some(session) = item.get("sessionID").and_then(Value::as_str) {
            session
        } else {
            continue;
        };
        if let Some(child) = direct_child(app, from, session_id) {
            working.insert(child);
        }
    }

    let mut running = Vec::new();
    let mut idle = Vec::new();
    for id in children {
        if crate::automation::is_run_session(&id) && !delegated.contains(&id) {
            continue;
        }
        let Some(child) = app.db.session_get(&id).ok().flatten() else {
            continue;
        };
        let busy = child
            .time
            .busy
            .is_some_and(|busy| child.time.idle.is_none_or(|idle| busy > idle));
        let status = if working.contains(&id) || busy {
            "running"
        } else {
            "idle"
        };
        let mut entry = serde_json::Map::new();
        entry.insert("id".into(), Value::String(id));
        if let Some(agent) = child.agent {
            entry.insert("agent".into(), Value::String(agent));
        }
        if let Some(title) = child.title {
            let title = truncate_chars(&clean_one_line(&title), COMPACTION_SUBAGENT_TITLE_MAX);
            if !title.is_empty() {
                entry.insert("title".into(), Value::String(title));
            }
        }
        entry.insert("status".into(), Value::String(status.into()));
        if status == "running" {
            running.push(Value::Object(entry));
        } else {
            idle.push(Value::Object(entry));
        }
    }
    idle.truncate(COMPACTION_SUBAGENTS_MAX_IDLE);
    running.extend(idle);
    running.truncate(COMPACTION_SUBAGENTS_MAX);
    running
}

/// `SessionCompactionBackground.collect`: only this session's own running background jobs.
pub(super) fn collect_compaction_background(app: &crate::app::App, session_id: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for recovery in app.jobs.running_background() {
        let value = match recovery {
            JobRecovery::Subagent { .. } => continue,
            JobRecovery::Codemode {
                session_id: owner,
                job_id,
            } if owner == session_id => {
                json!({ "kind": "codemode", "sessionID": owner, "jobID": job_id })
            }
            JobRecovery::Shell {
                session_id: owner,
                shell_id,
                command,
            } if owner == session_id => json!({
                "kind": "shell", "sessionID": owner, "shellID": shell_id,
                "command": truncate_chars(&clean_one_line(&command), COMPACTION_BACKGROUND_COMMAND_MAX),
            }),
            JobRecovery::Image {
                session_id: owner,
                path,
                model,
            } if owner == session_id => {
                json!({ "kind": "image", "sessionID": owner, "path": path, "model": model })
            }
            JobRecovery::Video {
                session_id: owner,
                path,
                video_id,
            } if owner == session_id => {
                json!({ "kind": "video", "sessionID": owner, "path": path, "videoID": video_id })
            }
            _ => continue,
        };
        out.push(value);
        if out.len() == COMPACTION_BACKGROUND_MAX {
            break;
        }
    }
    out
}

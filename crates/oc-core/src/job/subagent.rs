//! Subagent jobs: report bodies, notices, delivery, outstanding work, and starting subagents.

use std::collections::HashMap;
use std::sync::Arc;

use oc_tools::host::{JobInfo, JobRecovery, JobStatus};
use serde_json::{Value, json};

use super::{NO_TEXT, StartInput, owner_session};

pub(super) const STILL_RUNNING: &str = "\n\nBackground work still running:\n";

pub(super) fn clean(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `SubagentCompletion.formatBody`: the report body, then the background work still running for the child or its
/// descendants (`SessionBackground.outstanding` items), each from another session marked with it.
pub fn format_body(body: &str, child_session_id: &str, background: &[Value]) -> String {
    if background.is_empty() {
        return body.to_string();
    }
    let field = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let lines: Vec<String> = background
        .iter()
        .map(|item| {
            let session = field(item, "sessionID");
            let elsewhere = if session != child_session_id {
                format!(", in {session}")
            } else {
                String::new()
            };
            match item.get("kind").and_then(Value::as_str) {
                Some("codemode") => {
                    format!("- Code Mode script ({}{elsewhere})", field(item, "jobID"))
                }
                Some("shell") => format!(
                    "- shell ({}{elsewhere}): {}",
                    field(item, "shellID"),
                    clean(&field(item, "command"))
                ),
                Some("image") => format!(
                    "- image ({}{elsewhere}): {}",
                    field(item, "model"),
                    field(item, "path")
                ),
                _ => format!(
                    "- subagent ({}, sessionID: {}): {}",
                    field(item, "agent"),
                    field(item, "childSessionID"),
                    clean(&field(item, "description"))
                ),
            }
        })
        .collect();
    format!("{body}{STILL_RUNNING}{}", lines.join("\n"))
}

/// The `<background-result kind="subagent">` notice `SubagentCompletion.deliver` admits in the parent.
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentNotice {
    pub id: Option<String>,
    pub session_id: String,
    pub text: String,
    pub description: String,
    pub metadata: serde_json::Map<String, Value>,
}

/// `SubagentCompletion.deliver`'s notice for a finished period (`None` while running). The body is formatted from the
/// recovery's `outstanding` snapshot, and the model-facing tag says `running` for a completed report with work still
/// outstanding; the metadata keeps the real status. Older rows lack the snapshot and replay their recorded status
/// with their full body (2.3.1, #64026).
pub fn subagent_notice(
    status: JobStatus,
    output: Option<String>,
    error: Option<String>,
    notification_id: Option<String>,
    recovery: &JobRecovery,
) -> Option<SubagentNotice> {
    let JobRecovery::Subagent {
        parent_session_id,
        child_session_id,
        agent,
        description,
        outstanding,
    } = recovery
    else {
        return None;
    };
    if status == JobStatus::Running {
        return None;
    }
    let body = match status {
        JobStatus::Completed => output.unwrap_or_else(|| NO_TEXT.into()),
        JobStatus::Error => error.unwrap_or_else(|| "Subagent failed".into()),
        _ => output
            .or(error)
            .unwrap_or_else(|| "Subagent cancelled".into()),
    };
    let outstanding = outstanding.as_deref().unwrap_or_default();
    let state = if status == JobStatus::Completed && !outstanding.is_empty() {
        "running"
    } else {
        status.as_str()
    };
    let body = format_body(&body, child_session_id, outstanding);
    let mut metadata = serde_json::Map::new();
    metadata.insert("source".into(), "subagent".into());
    metadata.insert("childID".into(), child_session_id.clone().into());
    metadata.insert("agent".into(), agent.clone().into());
    metadata.insert("state".into(), status.as_str().into());
    Some(SubagentNotice {
        id: notification_id,
        session_id: parent_session_id.clone(),
        text: oc_tools::background_result::render(
            &format!(
                "kind=\"subagent\" sessionID=\"{child_session_id}\" state=\"{state}\" description=\"{description}\""
            ),
            &body,
        ),
        description: description.clone(),
        metadata,
    })
}

/// `SubagentCompletion.deliver`: admit the notice in the parent (without waking it) and acknowledge the row.
pub async fn deliver_subagent(
    app: &crate::app::App,
    status: JobStatus,
    output: Option<String>,
    error: Option<String>,
    notification_id: Option<String>,
    recovery: &JobRecovery,
) -> Result<(), crate::session::SessionError> {
    let Some(notice) = subagent_notice(status, output, error, notification_id.clone(), recovery)
    else {
        return Ok(());
    };
    app.sessions
        .synthetic(
            &notice.session_id,
            notice.id,
            notice.text,
            Some(notice.description),
            Some(notice.metadata),
            None,
        )
        .await?;
    if let Some(n) = &notification_id {
        // A subagent hands its restart doorbell to the parent's inbox row (upstream `deliver`).
        let parent = match recovery {
            JobRecovery::Subagent {
                parent_session_id, ..
            } => Some(parent_session_id.as_str()),
            _ => None,
        };
        app.jobs.complete_background_for(n, parent);
    }
    Ok(())
}

/// `SessionBackground.outstanding`: background jobs still running for the session or any of its descendants, as
/// `{kind, sessionID, ...}` items. `active` adds descendants holding an execution right now (such as a subagent
/// mid-turn whose job already settled), unless a running background job already lists them or their job was
/// cancelled.
pub fn outstanding(app: &crate::app::App, session_id: &str, active: &[String]) -> Vec<Value> {
    let mut parents: HashMap<String, Option<String>> = HashMap::new();
    let mut descends = |from: &str| {
        let mut seen = std::collections::HashSet::new();
        let mut current = Some(from.to_string());
        while let Some(id) = current {
            if id == session_id {
                return true;
            }
            if !seen.insert(id.clone()) {
                return false;
            }
            current = parents
                .entry(id.clone())
                .or_insert_with(|| {
                    app.db
                        .session_get(&id)
                        .ok()
                        .flatten()
                        .and_then(|s| s.parent_id)
                })
                .clone();
        }
        false
    };
    let mut items: Vec<Value> = app
        .jobs
        .running_background()
        .into_iter()
        .filter(|r| descends(owner_session(r)))
        .map(|r| match r {
            JobRecovery::Codemode { session_id, job_id } => {
                json!({ "kind": "codemode", "sessionID": session_id, "jobID": job_id })
            }
            JobRecovery::Shell { session_id, shell_id, command } => {
                json!({ "kind": "shell", "sessionID": session_id, "shellID": shell_id, "command": command })
            }
            JobRecovery::Image { session_id, path, model } => {
                json!({ "kind": "image", "sessionID": session_id, "path": path, "model": model })
            }
            JobRecovery::Video { session_id, path, video_id } => {
                json!({ "kind": "video", "sessionID": session_id, "path": path, "videoID": video_id })
            }
            JobRecovery::Subagent { parent_session_id, child_session_id, agent, description, .. } => json!({
                "kind": "subagent",
                "sessionID": parent_session_id,
                "childSessionID": child_session_id,
                "agent": agent,
                "description": description,
            }),
        })
        .collect();
    if active.is_empty() {
        return items;
    }
    let children: std::collections::HashSet<String> = items
        .iter()
        .filter(|i| i["kind"] == "subagent")
        .filter_map(|i| i["childSessionID"].as_str().map(str::to_string))
        .collect();
    for id in active {
        if id == session_id || children.contains(id) {
            continue;
        }
        // A cancelled child may still be draining while it cleans up.
        if app
            .jobs
            .get(id)
            .is_some_and(|j| j.status == JobStatus::Cancelled)
        {
            continue;
        }
        if !descends(id) {
            continue;
        }
        let Some(info) = app.db.session_get(id).ok().flatten() else {
            continue;
        };
        let Some(parent) = info.parent_id else {
            continue;
        };
        items.push(json!({
            "kind": "subagent",
            "sessionID": parent,
            "childSessionID": id,
            "agent": info.agent.unwrap_or_else(|| "subagent".into()),
            "description": info.title.unwrap_or_else(|| "Subagent".into()),
        }));
    }
    items
}

/// `SubagentJob.start`: a background job named after the child whose run is the child's execution
/// (`execution.resume`). The busy period's settled hook owns the report. Only an explicit caller cancel interrupts
/// the child; anything else leaves it resumable.
pub fn start_subagent(
    app: &Arc<crate::app::App>,
    recovery: JobRecovery,
    notification_id: Option<String>,
) -> JobInfo {
    let JobRecovery::Subagent {
        child_session_id,
        description,
        ..
    } = &recovery
    else {
        unreachable!("start_subagent needs a subagent recovery")
    };
    let id = child_session_id.clone();
    let title = description.clone();
    let generation_of = std::sync::Arc::new(std::sync::OnceLock::<u64>::new());
    struct Interrupt {
        app: Arc<crate::app::App>,
        id: String,
        generation: std::sync::Arc<std::sync::OnceLock<u64>>,
        finished: bool,
    }
    impl Drop for Interrupt {
        fn drop(&mut self) {
            if self.finished {
                return;
            }
            let Some(generation) = self.generation.get() else {
                return;
            };
            if !self.app.jobs.is_cancelled_generation(&self.id, *generation) {
                return;
            }
            if let (Some(c), Ok(handle)) = (
                self.app.coordinator.get().cloned(),
                tokio::runtime::Handle::try_current(),
            ) {
                let id = self.id.clone();
                handle.spawn(async move {
                    c.interrupt(&id, Some(crate::coordinator::Reason::User), false)
                        .await;
                });
            }
        }
    }
    let guard = Interrupt {
        app: app.clone(),
        id: id.clone(),
        generation: generation_of.clone(),
        finished: false,
    };
    let run_app = app.clone();
    let child = id.clone();
    let run = Box::pin(async move {
        let mut guard = guard;
        let Some(c) = run_app.coordinator.get().cloned() else {
            guard.finished = true;
            return Ok(String::new());
        };
        let exit = c.run(&child).await;
        match exit {
            crate::coordinator::Exit::Success => {
                guard.finished = true;
                Ok(String::new())
            }
            crate::coordinator::Exit::Failure(e) => {
                guard.finished = true;
                Err(e.to_string())
            }
            // The settled hook already cancelled this job, or the server is stopping: either way nothing settles here.
            crate::coordinator::Exit::Interrupted => {
                guard.finished = true;
                futures::future::pending().await
            }
        }
    });
    let info = app.jobs.start_input(StartInput {
        id: id.clone(),
        kind: "subagent".into(),
        title: Some(title),
        metadata_session: None,
        recovery: Some(recovery),
        notification_id,
        background: true,
        run,
    });
    if let Some((generation, _)) = app.jobs.current_generation(&id) {
        let _ = generation_of.set(generation);
    }
    info
}

pub fn parse_status(s: &str) -> JobStatus {
    match s {
        "running" => JobStatus::Running,
        "completed" => JobStatus::Completed,
        "error" => JobStatus::Error,
        _ => JobStatus::Cancelled,
    }
}

/// `SubagentCompletion.text`
pub fn subagent_text(message: Option<&oc_schema::Message>) -> String {
    let Some(oc_schema::Message::Assistant(a)) = message else {
        return NO_TEXT.into();
    };
    let t = a
        .content
        .iter()
        .filter_map(|c| match c {
            oc_schema::message::AssistantContent::Text { text, .. } if !text.is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if t.is_empty() { NO_TEXT.into() } else { t }
}

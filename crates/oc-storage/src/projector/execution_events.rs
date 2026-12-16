//! Project execution and assistant content events.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use oc_schema::Message;
use oc_schema::event::{InterruptReason, SessionEvent};
use oc_schema::id::message_from_event;
use oc_schema::message::*;
use oc_schema::types::*;

use super::{
    Committing, clear_current_retry, insert_message, query_message, replace_parts,
    running_compaction, update,
};

mod assistant;

/// Per-event state shared by the projection helpers below.
struct Run<'a> {
    c: &'a Connection,
    e: &'a Committing<'a>,
    s: &'a str,
    seq: i64,
    created: u64,
    meta: Option<Metadata>,
    from_event: String,
}

impl Run<'_> {
    fn append(&self, m: Message) -> rusqlite::Result<()> {
        insert_message(self.c, self.e, self.s, self.seq, &m)
    }

    fn idle(&self, outcome: Outcome, error: Option<SessionError>) -> rusqlite::Result<()> {
        clear_current_retry(self.c, self.e, self.s)?;
        self.append(Message::Idle {
            id: self.from_event.clone(),
            metadata: self.meta.clone(),
            time: Created {
                created: self.created,
            },
            outcome,
            error,
        })
    }
}

pub(super) fn run(c: &Connection, e: &Committing<'_>, seq: i64) -> anyhow::Result<()> {
    use SessionEvent as E;
    let created = e.created;
    let session = e.event.session_id().to_string();
    let s = session.as_str();
    let r = Run {
        c,
        e,
        s,
        seq,
        created,
        meta: e.metadata.cloned(),
        from_event: message_from_event(e.id),
    };
    match e.event {
        E::MessageContentUpdated {
            message_id,
            content,
            ..
        } => replace_parts(c, e, s, message_id, content)?,
        E::AgentSelected {
            agent, previous, ..
        } => agent_selected(&r, agent, previous)?,
        E::ModelSelected {
            model, previous, ..
        } => model_selected(&r, model, previous)?,
        E::Moved {
            location,
            project_id,
            subpath,
            ..
        } => moved(&r, location, project_id, subpath)?,
        E::ExecutionSucceeded { .. } => r.idle(Outcome::Succeeded, None)?,
        E::ExecutionFailed { error, .. } => r.idle(Outcome::Failed, Some(error.clone()))?,
        E::ExecutionInterrupted { reason, .. } => {
            if *reason == InterruptReason::Shutdown {
                clear_current_retry(c, e, s)?
            } else {
                r.idle(Outcome::Interrupted, None)?
            }
        }
        E::InstructionsUpdated {
            delta,
            text: Some(text),
            ..
        } => instructions_updated(&r, delta, text)?,
        E::InstructionsUpdated { .. } => {}
        E::Synthetic {
            text,
            description,
            metadata,
            ..
        } => r.append(Message::Synthetic {
            id: r.from_event.clone(),
            metadata: metadata.clone(),
            time: Created { created },
            text: text.clone(),
            description: description.clone(),
        })?,
        E::SkillActivated { id, name, text, .. } => r.append(Message::Skill {
            id: r.from_event.clone(),
            metadata: r.meta.clone(),
            time: Created { created },
            skill: id.clone(),
            name: name.clone(),
            text: text.clone(),
        })?,
        E::ShellStarted { shell, .. } => shell_started(&r, shell)?,
        E::ShellEnded { shell, output, .. } => shell_ended(&r, shell, output)?,
        E::CompactionStarted {
            reason, input_id, ..
        } => r.append(Message::Compaction(Box::new(Compaction {
            id: input_id.clone().unwrap_or_else(|| r.from_event.clone()),
            metadata: r.meta.clone(),
            time: Created { created },
            status: CompactionStatus::Running {
                reason: *reason,
                summary: String::new(),
            },
        })))?,
        E::CompactionEnded {
            reason,
            model,
            native,
            text,
            cost,
            tokens,
            ..
        } => compaction_ended(
            &r,
            CompactionStatus::Completed {
                reason: *reason,
                model: model.clone(),
                native: native.clone(),
                summary: text.clone(),
                cost: *cost,
                tokens: *tokens,
            },
        )?,
        E::CompactionFailed {
            reason,
            error,
            input_id,
            cost,
            tokens,
            ..
        } => compaction_failed(
            &r,
            input_id,
            CompactionStatus::Failed {
                reason: *reason,
                error: error.clone(),
                cost: *cost,
                tokens: *tokens,
            },
        )?,
        _ => assistant::project(&r)?,
    }
    Ok(())
}

fn agent_selected(r: &Run<'_>, agent: &str, previous: &Option<String>) -> anyhow::Result<()> {
    let previous = match previous {
        Some(p) => Some(p.clone()),
        None => {
            r.c.query_row("SELECT agent FROM session_v2 WHERE id = ?", [r.s], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
            .filter(|a| !a.is_empty())
        }
    };
    r.append(Message::AgentSwitched {
        id: r.from_event.clone(),
        metadata: r.meta.clone(),
        time: Created { created: r.created },
        agent: agent.to_string(),
        previous,
    })?;
    Ok(())
}

fn model_selected(
    r: &Run<'_>,
    model: &ModelRef,
    previous: &Option<ModelRef>,
) -> anyhow::Result<()> {
    let previous = match previous {
        Some(p) => Some(p.clone()),
        None => {
            r.c.query_row("SELECT model FROM session_v2 WHERE id = ?", [r.s], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten()
            .and_then(|m| serde_json::from_str::<ModelRef>(&m).ok())
        }
    };
    r.append(Message::ModelSwitched {
        id: r.from_event.clone(),
        metadata: r.meta.clone(),
        time: Created { created: r.created },
        model: model.clone(),
        previous,
    })?;
    Ok(())
}

fn moved(
    r: &Run<'_>,
    location: &LocationRef,
    project_id: &str,
    subpath: &Option<String>,
) -> anyhow::Result<()> {
    let previous =
        r.c.query_row(
            "SELECT directory, workspace_id, project_id, path FROM session_v2 WHERE id = ?",
            [r.s],
            |row| {
                Ok(PreviousLocation {
                    location: LocationRef {
                        directory: row.get(0)?,
                        workspace_id: row.get::<_, Option<String>>(1)?.filter(|w| !w.is_empty()),
                    },
                    project_id: Some(row.get(2)?),
                    subpath: row.get(3)?,
                })
            },
        )
        .optional()?;
    r.append(Message::LocationSwitched {
        id: r.from_event.clone(),
        metadata: r.meta.clone(),
        time: Created { created: r.created },
        location: location.clone(),
        project_id: Some(project_id.to_string()),
        subpath: subpath.clone(),
        previous,
    })?;
    Ok(())
}

fn instructions_updated(r: &Run<'_>, delta: &Map<String, Value>, text: &str) -> anyhow::Result<()> {
    let keys: Vec<String> = delta.keys().cloned().collect();
    let mut m = r.meta.clone().unwrap_or_default();
    m.insert("notice".into(), Value::String("instructions".into()));
    m.insert("instructionSources".into(), serde_json::json!(keys));
    // What the notice changed, so the state at any message can be rebuilt for forks and reverts.
    m.insert("instructionDelta".into(), Value::Object(delta.clone()));
    r.append(Message::System {
        id: r.from_event.clone(),
        metadata: Some(m),
        time: Created { created: r.created },
        text: text.to_string(),
        description: Some(format!("Instructions updated: {}", keys.join(", "))),
    })?;
    Ok(())
}

fn shell_started(r: &Run<'_>, shell: &ShellInfo) -> anyhow::Result<()> {
    let metadata = if shell.metadata.get("background") == Some(&Value::Bool(true)) {
        let mut m = r.meta.clone().unwrap_or_default();
        m.insert("background".into(), Value::Bool(true));
        Some(m)
    } else {
        r.meta.clone()
    };
    r.append(Message::Shell {
        id: r.from_event.clone(),
        metadata,
        time: CompletedTime {
            created: r.created,
            completed: None,
        },
        shell_id: shell.id.clone(),
        command: shell.command.clone(),
        status: shell.status,
        exit: None,
        output: None,
    })?;
    Ok(())
}

fn shell_ended(r: &Run<'_>, shell: &ShellInfo, output: &ShellOutput) -> anyhow::Result<()> {
    let current = query_message(
        r.c,
        false,
        "SELECT id, type, data FROM session_message WHERE session_id = ? AND type = 'shell' AND json_extract(data, '$.shellID') = ? ORDER BY seq DESC LIMIT 1",
        params![r.s, shell.id],
    )?;
    if let Some(Message::Shell {
        id,
        metadata,
        time,
        shell_id,
        command,
        ..
    }) = current
    {
        update(
            r.c,
            r.e,
            r.s,
            &Message::Shell {
                id,
                metadata,
                time: CompletedTime {
                    created: time.created,
                    completed: Some(r.created),
                },
                shell_id,
                command,
                status: shell.status,
                exit: shell.exit,
                output: Some(output.clone()),
            },
        )?;
    }
    Ok(())
}

fn compaction_ended(r: &Run<'_>, status: CompactionStatus) -> anyhow::Result<()> {
    if let Some(mut cur) = running_compaction(r.c, r.s)? {
        if let Some(m) = &r.meta {
            let mut merged = cur.metadata.clone().unwrap_or_default();
            merged.extend(m.clone());
            cur.metadata = Some(merged);
        }
        cur.status = status;
        update(r.c, r.e, r.s, &Message::Compaction(cur))?;
    } else {
        r.append(Message::Compaction(Box::new(Compaction {
            id: r.from_event.clone(),
            metadata: r.meta.clone(),
            time: Created { created: r.created },
            status,
        })))?;
    }
    Ok(())
}

fn compaction_failed(
    r: &Run<'_>,
    input_id: &Option<String>,
    status: CompactionStatus,
) -> anyhow::Result<()> {
    let current = running_compaction(r.c, r.s)?;
    let failed = Compaction {
        id: current
            .as_ref()
            .map(|c| c.id.clone())
            .or_else(|| input_id.clone())
            .unwrap_or_else(|| r.from_event.clone()),
        metadata: current
            .as_ref()
            .and_then(|c| c.metadata.clone())
            .or_else(|| r.meta.clone()),
        time: current
            .as_ref()
            .map(|c| c.time)
            .unwrap_or(Created { created: r.created }),
        status,
    };
    if current.is_some() {
        update(r.c, r.e, r.s, &Message::Compaction(Box::new(failed)))?;
    } else {
        r.append(Message::Compaction(Box::new(failed)))?;
    }
    Ok(())
}

// ---- Code Mode REPL persisted state (leaf-1.2.2; mirrors oc-core codemode_repl SQL) ----

//! Project execution and assistant content events.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use oc_schema::Message;
use oc_schema::event::{InterruptReason, SessionEvent};
use oc_schema::id::message_from_event;
use oc_schema::message::*;
use oc_schema::types::*;

use super::{
    Committing, PartMatch, append_part, clear_current_retry, current_assistant, get_assistant,
    insert_message, merge_native, query_message, replace_parts, running_compaction,
    terminal_snapshot, update, update_part, with_assistant,
};

pub(super) fn run(c: &Connection, e: &Committing<'_>, seq: i64) -> anyhow::Result<()> {
    use SessionEvent as E;
    let created = e.created;
    let meta = e.metadata.cloned();
    let from_event = message_from_event(e.id);
    let session = e.event.session_id().to_string();
    let s = session.as_str();
    let append = |m: Message| insert_message(c, e, s, seq, &m);
    let idle = |outcome: Outcome, error: Option<SessionError>| -> rusqlite::Result<()> {
        clear_current_retry(c, e, s)?;
        append(Message::Idle {
            id: from_event.clone(),
            metadata: meta.clone(),
            time: Created { created },
            outcome,
            error,
        })
    };
    match e.event {
        E::MessageContentUpdated {
            message_id,
            content,
            ..
        } => replace_parts(c, e, s, message_id, content)?,
        E::AgentSelected {
            agent, previous, ..
        } => {
            let previous = match previous {
                Some(p) => Some(p.clone()),
                None => c
                    .query_row("SELECT agent FROM session_v2 WHERE id = ?", [s], |r| {
                        r.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten()
                    .filter(|a| !a.is_empty()),
            };
            append(Message::AgentSwitched {
                id: from_event.clone(),
                metadata: meta.clone(),
                time: Created { created },
                agent: agent.clone(),
                previous,
            })?;
        }
        E::ModelSelected {
            model, previous, ..
        } => {
            let previous = match previous {
                Some(p) => Some(p.clone()),
                None => c
                    .query_row("SELECT model FROM session_v2 WHERE id = ?", [s], |r| {
                        r.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten()
                    .and_then(|m| serde_json::from_str::<ModelRef>(&m).ok()),
            };
            append(Message::ModelSwitched {
                id: from_event.clone(),
                metadata: meta.clone(),
                time: Created { created },
                model: model.clone(),
                previous,
            })?;
        }
        E::Moved {
            location,
            project_id,
            subpath,
            ..
        } => {
            let previous = c
                .query_row(
                    "SELECT directory, workspace_id, project_id, path FROM session_v2 WHERE id = ?",
                    [s],
                    |r| {
                        Ok(PreviousLocation {
                            location: LocationRef {
                                directory: r.get(0)?,
                                workspace_id: r
                                    .get::<_, Option<String>>(1)?
                                    .filter(|w| !w.is_empty()),
                            },
                            project_id: Some(r.get(2)?),
                            subpath: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            append(Message::LocationSwitched {
                id: from_event.clone(),
                metadata: meta.clone(),
                time: Created { created },
                location: location.clone(),
                project_id: Some(project_id.clone()),
                subpath: subpath.clone(),
                previous,
            })?;
        }
        E::ExecutionSucceeded { .. } => idle(Outcome::Succeeded, None)?,
        E::ExecutionFailed { error, .. } => idle(Outcome::Failed, Some(error.clone()))?,
        E::ExecutionInterrupted { reason, .. } => {
            if *reason == InterruptReason::Shutdown {
                clear_current_retry(c, e, s)?
            } else {
                idle(Outcome::Interrupted, None)?
            }
        }
        E::InstructionsUpdated {
            delta,
            text: Some(text),
            ..
        } => {
            let keys: Vec<String> = delta.keys().cloned().collect();
            let mut m = meta.clone().unwrap_or_default();
            m.insert("notice".into(), Value::String("instructions".into()));
            m.insert("instructionSources".into(), serde_json::json!(keys));
            append(Message::System {
                id: from_event.clone(),
                metadata: Some(m),
                time: Created { created },
                text: text.clone(),
                description: Some(format!("Instructions updated: {}", keys.join(", "))),
            })?;
        }
        E::InstructionsUpdated { .. } => {}
        E::Synthetic {
            text,
            description,
            metadata,
            ..
        } => append(Message::Synthetic {
            id: from_event.clone(),
            metadata: metadata.clone(),
            time: Created { created },
            text: text.clone(),
            description: description.clone(),
        })?,
        E::SkillActivated { id, name, text, .. } => append(Message::Skill {
            id: from_event.clone(),
            metadata: meta.clone(),
            time: Created { created },
            skill: id.clone(),
            name: name.clone(),
            text: text.clone(),
        })?,
        E::ShellStarted { shell, .. } => {
            let metadata = if shell.metadata.get("background") == Some(&Value::Bool(true)) {
                let mut m = meta.clone().unwrap_or_default();
                m.insert("background".into(), Value::Bool(true));
                Some(m)
            } else {
                meta.clone()
            };
            append(Message::Shell {
                id: from_event.clone(),
                metadata,
                time: CompletedTime {
                    created,
                    completed: None,
                },
                shell_id: shell.id.clone(),
                command: shell.command.clone(),
                status: shell.status,
                exit: None,
                output: None,
            })?;
        }
        E::ShellEnded { shell, output, .. } => {
            let current = query_message(
                c,
                false,
                "SELECT id, type, data FROM session_message WHERE session_id = ? AND type = 'shell' AND json_extract(data, '$.shellID') = ? ORDER BY seq DESC LIMIT 1",
                params![s, shell.id],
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
                    c,
                    e,
                    s,
                    &Message::Shell {
                        id,
                        metadata,
                        time: CompletedTime {
                            created: time.created,
                            completed: Some(created),
                        },
                        shell_id,
                        command,
                        status: shell.status,
                        exit: shell.exit,
                        output: Some(output.clone()),
                    },
                )?;
            }
        }
        E::StepStarted {
            assistant_message_id,
            agent,
            model,
            snapshot,
            started,
            ..
        } => {
            if let Some(mut a) = get_assistant(c, e, s, assistant_message_id)? {
                a.agent = agent.clone();
                a.model = model.clone();
                a.retry = None;
                a.error = None;
                a.finish = None;
                a.raw_finish = None;
                a.native = None;
                a.time = AssistantTime {
                    created: *started,
                    first_token: None,
                    streamed: None,
                    completed: None,
                };
                if let Some(snap) = snapshot {
                    let mut sn = a.snapshot.clone().unwrap_or_default();
                    sn.start = Some(snap.clone());
                    a.snapshot = Some(sn);
                }
                update(c, e, s, &Message::Assistant(a))?;
                return Ok(());
            }
            if let Some(mut cur) = current_assistant(c, e, s)? {
                cur.retry = None;
                cur.time.completed = Some(created);
                update(c, e, s, &Message::Assistant(cur))?;
            }
            append(Message::Assistant(Box::new(Assistant {
                id: assistant_message_id.clone(),
                metadata: meta.clone(),
                time: AssistantTime {
                    created: *started,
                    first_token: None,
                    streamed: None,
                    completed: None,
                },
                agent: agent.clone(),
                model: model.clone(),
                content: vec![],
                snapshot: snapshot.as_ref().map(|s| AssistantSnapshot {
                    start: Some(s.clone()),
                    end: None,
                    files: None,
                }),
                finish: None,
                raw_finish: None,
                native: None,
                cost: None,
                tokens: None,
                error: None,
                retry: None,
            })))?;
        }
        E::StepFirstToken {
            assistant_message_id,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.first_token = Some(created)
        })?,
        E::StepStreamed {
            assistant_message_id,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.streamed = Some(created)
        })?,
        E::StepEnded {
            assistant_message_id,
            finish,
            raw_finish,
            native,
            cost,
            tokens,
            snapshot,
            files,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.completed = Some(created);
            a.finish = Some(*finish);
            a.raw_finish = raw_finish.clone();
            a.native = native.clone();
            a.cost = Some(*cost);
            a.tokens = Some(*tokens);
            terminal_snapshot(a, snapshot, files);
        })?,
        E::StepFailed {
            assistant_message_id,
            error,
            finish,
            raw_finish,
            native,
            cost,
            tokens,
            snapshot,
            files,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.time.completed = Some(created);
            a.finish = Some(finish.unwrap_or(FinishReason::Error));
            a.raw_finish = raw_finish.clone();
            a.native = native.clone();
            a.error = Some(error.clone());
            a.retry = None;
            if let (Some(cost), Some(tokens)) = (cost, tokens) {
                a.cost = Some(*cost);
                a.tokens = Some(*tokens);
            }
            terminal_snapshot(a, snapshot, files);
        })?,
        E::TextStarted {
            assistant_message_id,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            AssistantContent::Text {
                text: String::new(),
                native: None,
            },
        )?,
        E::TextEnded {
            assistant_message_id,
            text,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Text, |part| {
            if let AssistantContent::Text { text: t, native: n } = part {
                *t = text.clone();
                *n = native.clone();
            }
            true
        })?,
        E::ToolInputStarted {
            assistant_message_id,
            id,
            name,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            AssistantContent::Tool {
                id: id.clone(),
                name: name.clone(),
                executed: None,
                native: None,
                state: Box::new(ToolState::Streaming {
                    input: String::new(),
                }),
                time: ToolTime {
                    created,
                    ran: None,
                    completed: None,
                },
            },
        )?,
        E::ToolInputEnded {
            assistant_message_id,
            id,
            text,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            if let AssistantContent::Tool { state: st, .. } = part
                && let ToolState::Streaming { input } = &mut **st
                && input.as_str() != text.as_str()
            {
                *input = text.clone();
                true
            } else {
                false
            }
        })?,
        E::ToolCalled {
            assistant_message_id,
            id,
            input,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            if let AssistantContent::Tool {
                executed: ex,
                native: n,
                time,
                state: st,
                ..
            } = part
            {
                *ex = Some(*executed);
                *n = native.clone().map(Box::new);
                time.ran = Some(created);
                **st = ToolState::Running {
                    input: input.clone(),
                    metadata: Map::new(),
                };
            }
            true
        })?,
        E::ToolSuccess {
            assistant_message_id,
            id,
            content,
            metadata,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            let AssistantContent::Tool {
                executed: ex,
                native: n,
                time,
                state: st,
                ..
            } = part
            else {
                return false;
            };
            let ToolState::Running { input, .. } = &mut **st else {
                return false;
            };
            let input = input.clone();
            *ex = Some(*executed || *ex == Some(true));
            merge_native(n, native);
            time.completed = Some(created);
            **st = ToolState::Completed {
                input,
                content: content.clone(),
                metadata: metadata.clone(),
            };
            true
        })?,
        E::ToolFailed {
            assistant_message_id,
            id,
            error,
            content,
            metadata,
            executed,
            native,
            ..
        } => update_part(c, e, s, assistant_message_id, PartMatch::Tool(id), |part| {
            let AssistantContent::Tool {
                executed: ex,
                native: n,
                time,
                state: st,
                ..
            } = part
            else {
                return false;
            };
            let input = match &mut **st {
                ToolState::Streaming { .. } => Map::new(),
                ToolState::Running { input, .. } => input.clone(),
                _ => return false,
            };
            *ex = Some(*executed || *ex == Some(true));
            merge_native(n, native);
            time.completed = Some(created);
            **st = ToolState::Error {
                input,
                error: error.clone(),
                content: content.clone(),
                metadata: metadata.clone(),
            };
            true
        })?,
        E::ReasoningStarted {
            assistant_message_id,
            native,
            ..
        } => append_part(
            c,
            e,
            s,
            assistant_message_id,
            AssistantContent::Reasoning {
                text: String::new(),
                native: native.clone(),
                time: Some(CompletedTime {
                    created,
                    completed: None,
                }),
            },
        )?,
        E::ReasoningEnded {
            assistant_message_id,
            text,
            native,
            ..
        } => update_part(
            c,
            e,
            s,
            assistant_message_id,
            PartMatch::IncompleteReasoning,
            |part| {
                if let AssistantContent::Reasoning {
                    text: t,
                    native: n,
                    time,
                } = part
                {
                    *t = text.clone();
                    *time = Some(CompletedTime {
                        created: time.map(|t| t.created).unwrap_or(created),
                        completed: Some(created),
                    });
                    if native.is_some() {
                        *n = native.clone();
                    }
                }
                true
            },
        )?,
        E::RetryScheduled {
            assistant_message_id,
            attempt,
            at,
            error,
            ..
        } => with_assistant(c, e, s, assistant_message_id, |a| {
            a.retry = Some(AssistantRetry {
                attempt: *attempt,
                at: *at,
                error: error.clone(),
            })
        })?,
        E::CompactionStarted {
            reason, input_id, ..
        } => append(Message::Compaction(Box::new(Compaction {
            id: input_id.clone().unwrap_or_else(|| from_event.clone()),
            metadata: meta.clone(),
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
        } => {
            let status = CompactionStatus::Completed {
                reason: *reason,
                model: model.clone(),
                native: native.clone(),
                summary: text.clone(),
                cost: *cost,
                tokens: *tokens,
            };
            if let Some(mut cur) = running_compaction(c, s)? {
                if let Some(m) = &meta {
                    let mut merged = cur.metadata.clone().unwrap_or_default();
                    merged.extend(m.clone());
                    cur.metadata = Some(merged);
                }
                cur.status = status;
                update(c, e, s, &Message::Compaction(cur))?;
            } else {
                append(Message::Compaction(Box::new(Compaction {
                    id: from_event.clone(),
                    metadata: meta.clone(),
                    time: Created { created },
                    status,
                })))?;
            }
        }
        E::CompactionFailed {
            reason,
            error,
            input_id,
            cost,
            tokens,
            ..
        } => {
            let current = running_compaction(c, s)?;
            let failed = Compaction {
                id: current
                    .as_ref()
                    .map(|c| c.id.clone())
                    .or_else(|| input_id.clone())
                    .unwrap_or_else(|| from_event.clone()),
                metadata: current
                    .as_ref()
                    .and_then(|c| c.metadata.clone())
                    .or_else(|| meta.clone()),
                time: current
                    .as_ref()
                    .map(|c| c.time)
                    .unwrap_or(Created { created }),
                status: CompactionStatus::Failed {
                    reason: *reason,
                    error: error.clone(),
                    cost: *cost,
                    tokens: *tokens,
                },
            };
            if current.is_some() {
                update(c, e, s, &Message::Compaction(Box::new(failed)))?;
            } else {
                append(Message::Compaction(Box::new(failed)))?;
            }
        }
        _ => {}
    }
    Ok(())
}

// ---- Code Mode REPL persisted state (leaf-1.2.2; mirrors oc-core codemode_repl SQL) ----

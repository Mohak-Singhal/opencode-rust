//! Project session lifecycle and metadata events.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use oc_schema::Message;
use oc_schema::event::{Delivery, InterruptReason, SessionEvent};

use super::{
    Committing, ProjectError, apply_usage, codemode_repl_delete_session,
    codemode_repl_release_from, delivery_str, insert_message_with, instruction_apply, json_opt,
    project_fork, run, terminal_summary, touch,
};

pub(super) fn project(c: &Connection, e: &Committing<'_>, seq: i64) -> anyhow::Result<()> {
    use SessionEvent as E;
    let created = e.created;
    match e.event {
        E::Created {
            session_id,
            project_id,
            location,
            subpath,
            parent_id,
            slug,
            title,
            agent,
            model,
            metadata,
            permissions,
            version,
        } => {
            let n = c.execute(
                "INSERT INTO session_v2 (id, project_id, workspace_id, parent_id, slug, directory, path, title, agent, model, metadata, permission, version, time_created, time_updated) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    session_id,
                    project_id,
                    location.workspace_id,
                    parent_id,
                    slug,
                    location.directory,
                    subpath,
                    title,
                    agent,
                    json_opt(model),
                    json_opt(metadata),
                    json_opt(permissions),
                    version,
                    created as i64,
                    created as i64
                ],
            )?;
            if n == 0 {
                return Err(ProjectError::SessionAlreadyProjected.into());
            }
        }
        E::Moved {
            session_id,
            location,
            project_id,
            subpath,
        } => {
            run(c, e, seq)?;
            c.execute(
                "UPDATE session_v2 SET directory = ?, path = ?, project_id = CASE WHEN ? = '' THEN project_id ELSE ? END, workspace_id = ?, time_updated = ? WHERE id = ?",
                params![location.directory, subpath, project_id, project_id, location.workspace_id, created as i64, session_id],
            )?;
        }
        E::Deleted { session_id } => {
            crate::stored::release_session(c, session_id)?;
            // CodeMode REPL persisted state (leaf-1.2.2): same transaction.
            codemode_repl_delete_session(c, session_id)?;
            c.execute("DELETE FROM session_v2 WHERE id = ?", [session_id])?;
        }
        E::AgentSelected {
            session_id, agent, ..
        } => {
            run(c, e, seq)?;
            c.execute(
                "UPDATE session_v2 SET agent = ?, time_updated = ? WHERE id = ?",
                params![agent, created as i64, session_id],
            )?;
        }
        E::ModelSelected {
            session_id, model, ..
        } => {
            run(c, e, seq)?;
            c.execute(
                "UPDATE session_v2 SET model = ?, time_updated = ? WHERE id = ?",
                params![serde_json::to_string(model)?, created as i64, session_id],
            )?;
        }
        E::Renamed { session_id, title } => {
            c.execute(
                "UPDATE session_v2 SET title = ?, time_updated = ? WHERE id = ?",
                params![title, created as i64, session_id],
            )?;
        }
        E::MetadataUpdated {
            session_id,
            metadata,
        } => {
            // `$opencode_experimental_cwd` is private session state: public metadata replacement must preserve it.
            let raw: Option<String> = c
                .query_row(
                    "SELECT metadata FROM session_v2 WHERE id = ?",
                    [session_id],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            let cwd = raw
                .and_then(|raw| serde_json::from_str::<oc_schema::Metadata>(&raw).ok())
                .and_then(|metadata| crate::session::read_stored_cwd(Some(metadata)).0);
            let stored = crate::session::write_stored_cwd(Some(metadata.clone()), cwd.as_ref());
            c.execute(
                "UPDATE session_v2 SET metadata = ?, time_updated = ? WHERE id = ?",
                params![
                    stored.map(|m| serde_json::to_string(&m)).transpose()?,
                    created as i64,
                    session_id
                ],
            )?;
        }
        E::Permissions {
            session_id,
            permissions,
        } => {
            c.execute(
                "UPDATE session_v2 SET permission = ?, time_updated = ? WHERE id = ?",
                params![
                    serde_json::to_string(permissions)?,
                    created as i64,
                    session_id
                ],
            )?;
        }
        E::Viewed { session_id, idle } => {
            c.execute(
                "UPDATE session_v2 SET time_viewed = max(?1, coalesce(time_viewed, ?1)) WHERE id = ?2",
                params![*idle as i64, session_id],
            )?;
        }
        E::Archived { session_id } => {
            c.execute(
                "UPDATE session_v2 SET time_archived = ?1, time_updated = ?1 WHERE id = ?2",
                params![created as i64, session_id],
            )?;
        }
        E::Unarchived { session_id } => {
            c.execute(
                "UPDATE session_v2 SET time_archived = NULL, time_updated = ? WHERE id = ?",
                params![created as i64, session_id],
            )?;
        }
        E::MessageContentUpdated { .. } => run(c, e, seq)?,
        E::UsageRecorded {
            session_id,
            cost,
            tokens,
            ..
        } => apply_usage(c, session_id, *cost, tokens, None)?,
        E::Forked { .. } => project_fork(c, e, seq)?,
        E::InboxDelivered {
            session_id,
            inbox_id,
        } => {
            let row: Option<(String, String)> = c
                .query_row(
                    "DELETE FROM session_inbox WHERE id = ? AND session_id = ? RETURNING type, payload",
                    params![inbox_id, session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((kind, payload)) = row else {
                return Err(ProjectError::LifecycleConflict(inbox_id.clone()).into());
            };
            let payload: Value = serde_json::from_str(&payload)?;
            let mut msg = Map::new();
            match kind.as_str() {
                "user" => {
                    for k in ["metadata", "text", "files", "agents", "skills"] {
                        if let Some(v) = payload.get(k) {
                            msg.insert(k.into(), v.clone());
                        }
                    }
                }
                "synthetic" => {
                    for k in ["text", "description", "metadata"] {
                        if let Some(v) = payload.get(k) {
                            msg.insert(k.into(), v.clone());
                        }
                    }
                }
                _ => return Ok(()),
            }
            msg.insert("id".into(), Value::String(inbox_id.clone()));
            msg.insert("type".into(), Value::String(kind));
            msg.insert("time".into(), serde_json::json!({ "created": created }));
            let (decodable, refs) = crate::stored::without_refs(Value::Object(msg));
            let message: Message = serde_json::from_value(decodable)?;
            insert_message_with(
                c,
                session_id,
                seq,
                &message,
                &refs,
                e.media,
                e.created as i64,
            )?;
        }
        E::InboxEnqueued {
            session_id,
            inbox_id,
            item,
        } => {
            let exists = c
                .query_row(
                    "SELECT id FROM session_message WHERE id = ?",
                    [inbox_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if exists {
                return Err(ProjectError::LifecycleConflict(inbox_id.clone()).into());
            }
            // `externalizePayload`: a user payload's inline files go to `blob` where the flag is on.
            let mut payload = item.payload.clone();
            if item.kind == "user" && e.media {
                let taken = crate::stored::externalize("user", &mut payload);
                crate::stored::save(c, &taken)?;
            }
            let n = c.execute(
                "INSERT INTO session_inbox (id, session_id, type, payload, delivery, enqueued_seq, time_created) VALUES (?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![
                    inbox_id,
                    session_id,
                    item.kind,
                    payload.to_string(),
                    delivery_str(item.delivery),
                    seq,
                    created as i64
                ],
            )?;
            if n == 0 {
                return Err(ProjectError::LifecycleConflict(inbox_id.clone()).into());
            }
            crate::stored::record_refs(c, session_id, inbox_id, seq, &payload)?;
            touch(c, session_id, created)?;
        }
        E::InboxCancelled {
            session_id,
            inbox_id,
        } => {
            let n = c.execute(
                "DELETE FROM session_inbox WHERE id = ? AND session_id = ? AND (delivery = 'queue' OR delivery = 'steer')",
                params![inbox_id, session_id],
            )?;
            if n == 0 {
                return Err(ProjectError::LifecycleConflict(inbox_id.clone()).into());
            }
            crate::stored::release_message(c, session_id, inbox_id)?;
        }
        E::InboxDeliveryChanged {
            session_id,
            inbox_id,
            delivery,
        } => {
            let from = match delivery {
                Delivery::Steer => Delivery::Queue,
                Delivery::Queue => Delivery::Steer,
            };
            let n = c.execute(
                "UPDATE session_inbox SET delivery = ? WHERE id = ? AND session_id = ? AND delivery = ?",
                params![delivery_str(*delivery), inbox_id, session_id, delivery_str(from)],
            )?;
            if n == 0 {
                return Err(ProjectError::LifecycleConflict(inbox_id.clone()).into());
            }
        }
        E::ExecutionSucceeded { session_id }
        | E::ExecutionFailed { session_id, .. }
        | E::ExecutionInterrupted { session_id, .. } => {
            run(c, e, seq)?;
            let outcome = match e.event {
                E::ExecutionSucceeded { .. } => "succeeded",
                E::ExecutionFailed { .. } => "failed",
                E::ExecutionInterrupted {
                    reason: InterruptReason::Shutdown,
                    ..
                } => return Ok(()),
                _ => "interrupted",
            };
            c.execute(
                "UPDATE session_v2 SET time_idle = max(?1, coalesce(time_idle + 1, ?1)), idle_outcome = ?2 WHERE id = ?3",
                params![created as i64, outcome, session_id],
            )?;
        }
        E::InstructionsUpdated {
            session_id, delta, ..
        } => {
            run(c, e, seq)?;
            instruction_apply(c, session_id, seq, delta)?;
        }
        E::StepStarted { session_id, .. } => {
            run(c, e, seq)?;
            touch(c, session_id, created)?;
        }
        E::StepEnded {
            session_id,
            cost,
            tokens,
            ..
        } => {
            run(c, e, seq)?;
            apply_usage(c, session_id, *cost, tokens, Some(created))?;
        }
        E::StepFailed {
            session_id,
            cost,
            tokens,
            ..
        } => {
            run(c, e, seq)?;
            match (cost, tokens) {
                (Some(cost), Some(tokens)) => {
                    apply_usage(c, session_id, *cost, tokens, Some(created))?
                }
                _ => touch(c, session_id, created)?,
            }
        }
        E::CompactionEnded { session_id, .. } => {
            run(c, e, seq)?;
            c.execute(
                "UPDATE instruction_state SET epoch_start = ?1, through_seq = ?1, initial_values = current_values WHERE session_id = ?2",
                params![seq, session_id],
            )?;
        }
        E::RevertStaged { session_id, revert } => {
            c.execute(
                "UPDATE session_v2 SET revert = ?, time_updated = ? WHERE id = ?",
                params![serde_json::to_string(revert)?, created as i64, session_id],
            )?;
        }
        E::RevertCleared { session_id } => {
            c.execute(
                "UPDATE session_v2 SET revert = NULL, time_updated = ? WHERE id = ?",
                params![created as i64, session_id],
            )?;
        }
        E::RevertCommitted { session_id, to } => {
            let boundary: Option<i64> = c
                .query_row(
                    "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
                    params![session_id, to],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(boundary) = boundary else {
                return Err(ProjectError::Other(format!(
                    "Revert boundary message not found: {to}"
                ))
                .into());
            };
            c.execute(
                "DELETE FROM session_message WHERE session_id = ? AND seq >= ?",
                params![session_id, boundary],
            )?;
            c.execute(
                "DELETE FROM session_inbox WHERE session_id = ? AND enqueued_seq >= ?",
                params![session_id, boundary],
            )?;
            // The boundary took the terminal messages with it, so the summary follows the newest one left.
            terminal_summary(c, session_id)?;
            c.execute(
                "UPDATE session_v2 SET revert = NULL, time_updated = ? WHERE id = ?",
                params![created as i64, session_id],
            )?;
            // `InstructionState.rewind`: the fold is cleared only when the revert removed an update or the
            // epoch start; otherwise its baseline still matches the surviving history and keeps the prompt cache.
            c.execute(
                "DELETE FROM instruction_state WHERE session_id = ? AND through_seq >= ?",
                params![session_id, boundary],
            )?;
            crate::stored::release_from(c, session_id, boundary)?;
            // CodeMode REPL persisted state at/after the revert boundary.
            codemode_repl_release_from(c, session_id, boundary)?;
        }
        // The start of the session's latest execution; `time_updated` is left alone.
        E::ExecutionStarted { session_id } => {
            c.execute(
                "UPDATE session_v2 SET time_busy = ? WHERE id = ?",
                params![created as i64, session_id],
            )?;
        }
        _ => run(c, e, seq)?,
    }
    Ok(())
}

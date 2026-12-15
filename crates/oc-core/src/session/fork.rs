//! Session fork/delete (split from `session` for size): a second
//! `impl Sessions` block in a child module.

use oc_schema::event::SessionEvent;
use oc_schema::types::{ForkBoundary, ForkBoundaryType, SessionInfo};

use super::{SessionError, Sessions};

// ---------- fork / delete (`core/src/session.ts:319-377`) ----------

#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error("Session has no messages to fork")]
    Empty,
    #[error("Message not found: {0}")]
    MessageNotFound(String),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl Sessions {
    /// Fork `session_id` before `before` (exclusive) or through its latest message.
    pub fn fork(&self, session_id: &str, before: Option<&str>) -> Result<SessionInfo, ForkError> {
        self.get(session_id)?;
        let msgs = self.bus.db().session_messages(session_id)?;
        let boundary = match before {
            Some(id) => {
                if !msgs.iter().any(|(_, m)| m.id() == id) {
                    return Err(ForkError::MessageNotFound(id.into()));
                }
                ForkBoundary {
                    kind: ForkBoundaryType::Before,
                    message_id: id.into(),
                }
            }
            None => {
                let Some((_, last)) = msgs.last() else {
                    return Err(ForkError::Empty);
                };
                ForkBoundary {
                    kind: ForkBoundaryType::Through,
                    message_id: last.id().into(),
                }
            }
        };
        let instructions = crate::instructions::state::current(&self.bus, session_id)?;
        let entries: Vec<oc_schema::event::InstructionEntryValue> = self.bus.db().with(|c| {
            let mut s = c.prepare("SELECT key, value, removed FROM instruction_entry WHERE session_id = ? ORDER BY key")?;

            s
                .query_map([session_id], |r| {
                    let v: Option<String> = r.get(1)?;
                    Ok(oc_schema::event::InstructionEntryValue {
                        key: r.get(0)?,
                        value: v.and_then(|v| serde_json::from_str(&v).ok()),
                        removed: r.get(2)?,
                    })
                })?
                .collect()
        })?;
        let id = oc_schema::id::session();
        self.bus.commit_one(SessionEvent::Forked {
            session_id: id.clone(),
            parent_id: session_id.into(),
            boundary,
            instructions,
            instruction_entries: (!entries.is_empty()).then_some(entries),
        })?;
        Ok(self.get(&id)?)
    }

    /// Delete a session and its children (callers interrupt execution first).
    pub fn remove(&self, session_id: &str) -> Result<(), SessionError> {
        self.get(session_id)?;
        if let Some(repl) = &self.repl {
            repl.forget(session_id);
        }
        let children: Vec<String> = self.bus.db().with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE parent_id = ?")?;

            s.query_map([session_id], |r| r.get(0))?.collect()
        })?;
        for child in children {
            let _ = self.remove(&child);
        }
        self.bus.commit_one(SessionEvent::Deleted {
            session_id: session_id.into(),
        })?;
        self.bus.db().with(|c| {
            c.execute("DELETE FROM event WHERE aggregate_id = ?", [session_id])?;
            c.execute(
                "DELETE FROM event_sequence WHERE aggregate_id = ?",
                [session_id],
            )
        })?;
        Ok(())
    }

    pub fn revert_clear(&self, session_id: &str) -> Result<(), SessionError> {
        self.get(session_id)?;
        if let Some(repl) = &self.repl {
            repl.forget(session_id);
        }
        self.bus.commit_one(SessionEvent::RevertCleared {
            session_id: session_id.into(),
        })?;
        Ok(())
    }

    pub fn revert_commit_now(&self, session_id: &str) -> Result<(), SessionError> {
        let s = self.get(session_id)?;
        self.commit_revert(&s)?;
        Ok(())
    }
}

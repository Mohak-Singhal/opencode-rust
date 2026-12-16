//! Durable event commit and session projection (`core/src/bus.ts` commitDurableEvent,
//! `core/src/session/projector.ts`, `core/src/session/message-updater.ts`).

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use oc_schema::Message;
use oc_schema::event::{Delivery, SessionEvent};
use oc_schema::types::*;

use crate::db::Database;

mod execution_events;
mod fork;
mod messages;
mod repl;
mod session_events;

use execution_events::run;
use fork::project_fork;
use messages::{
    PartMatch, append_part, current_assistant, get_assistant, insert_message, insert_message_with,
    merge_native, query_message, replace_parts, running_compaction, terminal_snapshot, update,
    update_part, with_assistant,
};
use repl::{codemode_repl_delete_session, codemode_repl_fork, codemode_repl_release_from};
use session_events::project;

/// A durable event being committed.
pub struct Committing<'a> {
    pub id: &'a str,
    pub created: u64,
    pub metadata: Option<&'a Metadata>,
    pub event: &'a SessionEvent,
    /// `SessionBlob.enabled` where the event projects: `experimental.media_blob` of the session's location (the
    /// parent's for `session.forked`, `ForkMedia`). On, inline media is stored in `blob` behind `media:` refs.
    pub media: bool,
    /// `partRowsEnabled`: `experimental.part_rows` of the config the event projects under (the session's location;
    /// off outside any location). On, each assistant part is its own `session_part` row written by the part methods
    /// and envelope updates leave the row's `content` alone; off, every assistant event rewrites the whole message
    /// (into the part rows the message already has, if any).
    pub part_rows: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("Session already projected")]
    SessionAlreadyProjected,
    #[error("Lifecycle conflict for {0}")]
    LifecycleConflict(String),
    #[error("{0}")]
    Other(String),
}

/// Sequence handling shared by every durable aggregate.
pub fn latest_seq(c: &Connection, aggregate: &str) -> rusqlite::Result<i64> {
    Ok(c.query_row(
        "SELECT seq FROM event_sequence WHERE aggregate_id = ?",
        [aggregate],
        |r| r.get::<_, i64>(0),
    )
    .optional()?
    .unwrap_or(-1))
}

pub fn store_seq(c: &Connection, aggregate: &str, seq: i64) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO event_sequence (aggregate_id, seq, owner_id) VALUES (?, ?, NULL) ON CONFLICT(aggregate_id) DO UPDATE SET seq = max(seq, excluded.seq)",
        params![aggregate, seq],
    )?;
    Ok(())
}

/// `Bus.reserveSequence`
pub fn reserve_seq(c: &Connection, aggregate: &str, seq: i64) -> rusqlite::Result<()> {
    store_seq(c, aggregate, seq)
}

impl Database {
    /// Commit a batch of durable session events for one session in one immediate transaction.
    /// `hook` runs after each event's projection (publisher `commit(seq)` hooks).
    /// Returns the assigned sequence numbers.
    pub fn commit_session_events(
        &self,
        events: &[Committing<'_>],
        mut hook: impl FnMut(&Connection, usize, i64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Vec<i64>> {
        let Some(first) = events.first() else {
            return Ok(vec![]);
        };
        let aggregate = first.event.session_id().to_string();
        if events.iter().any(|e| e.event.session_id() != aggregate) {
            anyhow::bail!("Published events must belong to the same aggregate");
        }
        self.immediate(|c| {
            let latest = latest_seq(c, &aggregate)?;
            let mut seqs = Vec::with_capacity(events.len());
            for (i, e) in events.iter().enumerate() {
                let seq = latest + 1 + i as i64;
                project(c, e, seq)?;
                hook(c, i, seq)?;
                seqs.push(seq);
            }
            let last = *seqs.last().expect("events is non-empty, checked above");
            if events.len() == 1 {
                store_seq(c, &aggregate, last)?;
            } else {
                c.execute(
                    "INSERT INTO event_sequence (aggregate_id, seq, owner_id) VALUES (?, ?, NULL) ON CONFLICT(aggregate_id) DO UPDATE SET seq = excluded.seq",
                    params![aggregate, last],
                )?;
            }
            Ok(seqs)
        })
    }

    /// Commit one durable event.
    pub fn commit_session_event(&self, e: Committing<'_>) -> anyhow::Result<i64> {
        Ok(self.commit_session_events(std::slice::from_ref(&e), |_, _, _| Ok(()))?[0])
    }

    /// Session usage totals for `session.usage.updated`.
    pub fn session_usage(&self, session_id: &str) -> anyhow::Result<Option<(f64, TokenUsage)>> {
        self.with(|c| {
            c.query_row(
                "SELECT cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write FROM session_v2 WHERE id = ?",
                [session_id],
                |r| {
                    Ok((
                        r.get::<_, f64>(0)?,
                        TokenUsage {
                            input: r.get::<_, i64>(1)? as u64,
                            output: r.get::<_, i64>(2)? as u64,
                            reasoning: r.get::<_, i64>(3)? as u64,
                            cache: CacheUsage { read: r.get::<_, i64>(4)? as u64, write: r.get::<_, i64>(5)? as u64 },
                        },
                    ))
                },
            )
            .optional()
        })
    }
}

fn json_opt<T: serde::Serialize>(v: &Option<T>) -> Option<String> {
    v.as_ref()
        .map(|v| serde_json::to_string(v).expect("event fields are plain serializable data"))
}

fn touch(c: &Connection, session: &str, created: u64) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE session_v2 SET time_updated = ? WHERE id = ?",
        params![created as i64, session],
    )?;
    Ok(())
}

fn apply_usage(
    c: &Connection,
    session: &str,
    cost: f64,
    t: &TokenUsage,
    updated: Option<u64>,
) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE session_v2 SET cost = cost + ?, tokens_input = tokens_input + ?, tokens_output = tokens_output + ?, tokens_reasoning = tokens_reasoning + ?, tokens_cache_read = tokens_cache_read + ?, tokens_cache_write = tokens_cache_write + ?, time_updated = coalesce(?, time_updated) WHERE id = ?",
        params![
            cost,
            t.input as i64,
            t.output as i64,
            t.reasoning as i64,
            t.cache.read as i64,
            t.cache.write as i64,
            updated.map(|u| u as i64),
            session
        ],
    )?;
    Ok(())
}

fn fork_title(value: Option<String>) -> Option<String> {
    let value = value?;
    let re = regex::Regex::new(r"^(.+) \(fork #(\d+)\)$").expect("constant regex");
    if let Some(m) = re.captures(&value) {
        let n: u64 = m[2].parse().unwrap_or(0);
        return Some(format!("{} (fork #{})", &m[1], n + 1));
    }
    Some(format!("{value} (fork #1)"))
}

/// `terminalSummary`: the session's summary columns follow the newest surviving terminal message at `now`,
/// without advancing it. A committed revert removes that message's successor, so the columns it projected
/// (the outcome and when the session last went idle) have to follow the newest one left instead of keeping
/// the outcome the revert reverted away.
fn terminal_summary(c: &Connection, session: &str) -> rusqlite::Result<()> {
    // A start after the newest terminal is an execution still running, which a revert commit can land during.
    const RUNNING: &str = "time_busy > coalesce(time_idle, -1)";
    let terminal: Option<(String, i64)> = c
        .query_row(
            "SELECT json_extract(data, '$.outcome'), time_created FROM session_message \
             WHERE session_id = ? AND type = 'idle' ORDER BY seq DESC LIMIT 1",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((outcome, time)) = terminal else {
        c.execute(
            &format!(
                "UPDATE session_v2 SET idle_outcome = NULL, time_idle = NULL, \
                 time_busy = case when {RUNNING} then time_busy else NULL end WHERE id = ?"
            ),
            params![session],
        )?;
        return Ok(());
    };
    // Otherwise a start after the newest terminal belonged to an execution whose messages no longer survive.
    c.execute(
        &format!(
            "UPDATE session_v2 SET idle_outcome = ?, time_idle = ?, \
             time_busy = case when {RUNNING} then time_busy else min(coalesce(time_busy, ?), ?) end WHERE id = ?"
        ),
        params![outcome, time, time, time, session],
    )?;
    Ok(())
}

fn delivery_str(d: Delivery) -> &'static str {
    match d {
        Delivery::Steer => "steer",
        Delivery::Queue => "queue",
    }
}

fn instruction_apply(
    c: &Connection,
    session: &str,
    seq: i64,
    delta: &Map<String, Value>,
) -> anyhow::Result<()> {
    let stored: Option<String> = c
        .query_row(
            "SELECT current_values FROM instruction_state WHERE session_id = ?",
            [session],
            |r| r.get(0),
        )
        .optional()?;
    let mut current: Map<String, Value> = stored
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    for (k, v) in delta {
        if v.as_str() == Some("removed") {
            current.shift_remove(k);
        } else {
            current.insert(k.clone(), v.clone());
        }
    }
    let json = Value::Object(current).to_string();
    if stored.is_none() {
        c.execute(
            "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) VALUES (?, ?, ?, ?, ?)",
            params![session, seq, seq, json, json],
        )?;
    } else {
        c.execute(
            "UPDATE instruction_state SET through_seq = ?, current_values = ? WHERE session_id = ?",
            params![seq, json, session],
        )?;
    }
    Ok(())
}

/// The instruction state over `session` through message `seq`
/// (`InstructionState.at`): the epoch baseline plus the deltas of the
/// update notices up to it. `None` before the epoch start or when a notice
/// predates recorded deltas (pre-2.5.1 rows).
#[allow(clippy::type_complexity)]
fn instruction_at(
    c: &Connection,
    session: &str,
    seq: i64,
) -> anyhow::Result<Option<(i64, Map<String, Value>, i64, Map<String, Value>)>> {
    let row: Option<(i64, i64, String, String)> = c
        .query_row(
            "SELECT epoch_start, through_seq, initial_values, current_values FROM instruction_state WHERE session_id = ?",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((epoch_start, through_seq, initial_json, current_json)) = row else {
        return Ok(None);
    };
    if seq < epoch_start {
        return Ok(None);
    }
    let initial: Map<String, Value> = serde_json::from_str(&initial_json).unwrap_or_default();
    if seq >= through_seq {
        let current: Map<String, Value> = serde_json::from_str(&current_json).unwrap_or_default();
        return Ok(Some((epoch_start, initial, through_seq, current)));
    }
    let notices: Vec<(i64, String)> = {
        let mut s = c.prepare(
            "SELECT seq, data FROM session_message WHERE session_id = ? AND type = 'system' AND seq >= ? AND seq <= ? AND json_extract(data, '$.metadata.notice') = 'instructions' ORDER BY seq ASC",
        )?;
        let rows = s.query_map(params![session, epoch_start, seq], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut current = initial.clone();
    let mut through = epoch_start;
    for (notice_seq, data) in &notices {
        let parsed: Value = serde_json::from_str(data).unwrap_or(Value::Null);
        let Some(delta) = parsed
            .get("metadata")
            .and_then(|m| m.get("instructionDelta"))
            .and_then(|d| d.as_object())
        else {
            return Ok(None);
        };
        for (k, v) in delta {
            if v.as_str() == Some("removed") {
                current.shift_remove(k);
            } else {
                current.insert(k.clone(), v.clone());
            }
        }
        through = *notice_seq;
    }
    Ok(Some((epoch_start, initial, through, current)))
}

/// After a committed revert removed messages from `boundary` on, fold only
/// the surviving updates, keeping the baseline (`InstructionState.rewind`).
/// Clears the state when the revert removed the epoch start or the
/// surviving updates cannot be rebuilt.
fn instruction_rewind(c: &Connection, session: &str, boundary: i64) -> anyhow::Result<()> {
    let through: Option<i64> = c
        .query_row(
            "SELECT through_seq FROM instruction_state WHERE session_id = ?",
            [session],
            |r| r.get(0),
        )
        .optional()?;
    let Some(through) = through else {
        return Ok(());
    };
    if through < boundary {
        return Ok(());
    }
    match instruction_at(c, session, boundary - 1)? {
        Some((_, _, kept_through, kept_current)) => {
            c.execute(
                "UPDATE instruction_state SET through_seq = ?, current_values = ? WHERE session_id = ?",
                params![kept_through, Value::Object(kept_current).to_string(), session],
            )?;
        }
        None => {
            c.execute(
                "DELETE FROM instruction_state WHERE session_id = ?",
                [session],
            )?;
        }
    }
    Ok(())
}

fn clear_current_retry(c: &Connection, e: &Committing<'_>, session: &str) -> rusqlite::Result<()> {
    if let Some(mut a) = current_assistant(c, e, session)?
        && a.retry.is_some()
    {
        a.retry = None;
        update(c, e, session, &Message::Assistant(a))?;
    }
    Ok(())
}

/// `SessionMessageUpdater.update` with the SQL adapter from `projector.ts`.
#[cfg(test)]
mod tests;

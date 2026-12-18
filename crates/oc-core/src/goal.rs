//! `/goal` (`core/src/plugin/goal.ts`): the built-in `opencode.goal` plugin, written natively.
//!
//! A session's goal lives in the plugin's storage (`plugin:<utf-16 hex "opencode.goal">:session:<id>`). Clients
//! read it through the `opencode.goal` RPC (`get`) and follow `rpc.opencode.goal.changed`, published in the
//! session's location on every write. The `goal` command sets, pauses, resumes and clears it; the idle hook asks
//! a reviewer whether the objective is met and either continues the same execution with a synthetic continuation
//! or settles the goal; the `context` hook reminds the model of an active goal a compaction may have hidden; a
//! 30-minute watchdog pauses a goal that waits on background work that never reports.
//!
//! Upstream runs one plugin instance per location; the state is global, so opencode-rs keeps one instance per server
//! process ([`Goals`] on the runner engine) and checks per location whether the built-in is enabled.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use oc_ai::types::{ContentPart, Message as LlmMessage, Role};
use oc_schema::types::Metadata;
use oc_storage::Database;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::bus::Bus;

mod judge;
mod lifecycle;
mod text;

pub use text::{escape, render, truncate, unquote};
use text::{invalid_input, objective_block};

pub const PLUGIN_ID: &str = "opencode.goal";
pub const COMMAND: &str = "goal";
pub const DESCRIPTION: &str = "keep working until an objective is met [pause|resume|clear]";
pub const USAGE: &str = "Usage: /goal <objective> | pause | resume | clear";
/// The RPC id clients call (`POST /api/rpc/opencode.goal/get`).
pub const RPC_ID: &str = "opencode.goal";
/// `rpc.<id>.changed`, published on every write.
pub const CHANGED: &str = "rpc.opencode.goal.changed";
pub const MAX_OBJECTIVE: usize = 4_000;
pub const MAX_ROUNDS: u64 = 50;
pub const MAX_STALLS: f64 = 3.0;
/// How long an active goal may sit idle, waiting on background work that never reports, before it pauses.
pub const WAIT_LIMIT: Duration = Duration::from_secs(30 * 60);
/// Storage key prefix of a session's goal (inside the plugin's namespace).
const PREFIX: &str = "session:";

const KICKOFF: &str = include_str!("../../../assets/prompt/goal/kickoff.txt");
const CONTINUATION: &str = include_str!("../../../assets/prompt/goal/continuation.txt");
const JUDGE: &str = include_str!("../../../assets/prompt/goal/judge.txt");
const REMINDER: &str = include_str!("../../../assets/prompt/goal/reminder.txt");

/// The events the goal plugin follows (`ctx.event.subscribe({types})`).
const WATCHED: [&str; 9] = [
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.interrupted",
    "session.execution.failed",
    "session.step.started",
    "session.step.ended",
    "session.inbox.cancelled",
    "session.revert.committed",
    "session.deleted",
];

/// `Goal.State` field names in schema order.
const FIELDS: [&str; 9] = [
    "id",
    "objective",
    "status",
    "reason",
    "rounds",
    "maxRounds",
    "stalls",
    "boot",
    "updatedAt",
];

/// `Goal.State`. The object keeps the key order the plugin wrote it in (a JS spread over the decoded state
/// appends new keys), which is what storage holds; RPC answers and events encode it in schema order.
#[derive(Debug, Clone, PartialEq)]
pub struct Goal(Map<String, Value>);

impl Goal {
    /// `Schema.decodeUnknownOption(Goal.State)`: the declared keys in schema order, or `None`.
    pub fn decode(value: &Value) -> Option<Goal> {
        let object = value.as_object()?;
        let mut out = Map::new();
        for field in FIELDS {
            let value = object.get(field);
            match field {
                "reason" | "stalls" => {
                    let Some(value) = value else { continue };
                    let ok = if field == "reason" {
                        value.is_string()
                    } else {
                        value.is_number()
                    };
                    if !ok {
                        return None;
                    }
                    out.insert(field.into(), value.clone());
                }
                "rounds" | "maxRounds" | "updatedAt" => {
                    out.insert(field.into(), value.filter(|v| v.is_number())?.clone());
                }
                "status" => {
                    let status = value?.as_str()?;
                    if !matches!(status, "active" | "paused" | "complete") {
                        return None;
                    }
                    out.insert(field.into(), json!(status));
                }
                _ => {
                    out.insert(field.into(), json!(value?.as_str()?));
                }
            }
        }
        Some(Goal(out))
    }

    fn new(fields: Vec<(&str, Value)>) -> Goal {
        Goal(
            fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    fn str(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or_default()
    }

    fn num(&self, key: &str) -> f64 {
        self.0.get(key).and_then(Value::as_f64).unwrap_or_default()
    }

    pub fn id(&self) -> &str {
        self.str("id")
    }
    pub fn objective(&self) -> &str {
        self.str("objective")
    }
    pub fn status(&self) -> &str {
        self.str("status")
    }
    pub fn boot(&self) -> &str {
        self.str("boot")
    }
    pub fn reason(&self) -> Option<&str> {
        self.0.get("reason").and_then(Value::as_str)
    }
    pub fn rounds(&self) -> f64 {
        self.num("rounds")
    }
    pub fn max_rounds(&self) -> f64 {
        self.num("maxRounds")
    }
    pub fn stalls(&self) -> Option<f64> {
        self.0.get("stalls").and_then(Value::as_f64)
    }
    pub fn updated_at(&self) -> f64 {
        self.num("updatedAt")
    }

    /// `{...goal, ...updates}`: existing keys keep their place, new ones are appended.
    fn with(&self, updates: Vec<(&str, Value)>) -> Goal {
        let mut out = self.0.clone();
        for (k, v) in updates {
            out.insert(k.to_string(), v);
        }
        Goal(out)
    }

    /// The stored object (the plugin's own key order).
    pub fn stored(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// Encoded through `Goal.State` (schema key order), as RPC answers and events carry it.
    pub fn encoded(&self) -> Value {
        let mut out = Map::new();
        for field in FIELDS {
            if let Some(v) = self.0.get(field) {
                out.insert(field.into(), v.clone());
            }
        }
        Value::Object(out)
    }
}

/// A JS number as JSON (integral values without a fraction).
fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `String(n)` for the numbers goals hold.
fn js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn now() -> f64 {
    oc_schema::id::now_ms() as f64
}

/// The storage key of a session's goal.
pub fn key(session_id: &str) -> String {
    format!(
        "{}{PREFIX}{session_id}",
        oc_plugin::storage::namespace(PLUGIN_ID)
    )
}

/// `read(sessionID)`
pub fn read(db: &Database, session_id: &str) -> anyhow::Result<Option<Goal>> {
    Ok(db.kv_get(&key(session_id))?.as_ref().and_then(Goal::decode))
}

/// `write(sessionID, goal)`: store (or remove) it, then publish `rpc.opencode.goal.changed` in the session's
/// location.
pub fn write(
    db: &Database,
    bus: &Bus,
    session_id: &str,
    goal: Option<&Goal>,
) -> anyhow::Result<()> {
    match goal {
        Some(goal) => db.kv_set(&key(session_id), &goal.stored())?,
        None => db.kv_remove(&key(session_id))?,
    }
    let data =
        json!({ "sessionID": session_id, "goal": goal.map(Goal::encoded).unwrap_or(Value::Null) });
    bus.publish_session_ephemeral(session_id, CHANGED, data);
    Ok(())
}

/// Whether `current` is the exact goal revision (`id`, `status`, `updatedAt`) a decision was made on.
pub(crate) fn same_revision(current: Option<&Goal>, expected: &Goal) -> bool {
    current.is_some_and(|c| {
        c.id() == expected.id()
            && c.updated_at() == expected.updated_at()
            && c.status() == expected.status()
    })
}

/// Monotonic `updatedAt` so consecutive writes in the same millisecond still advance the revision.
pub(crate) fn next_updated_at(goal: &Goal) -> f64 {
    now().max(goal.updated_at() + 1.0)
}

/// Whether the session's inbox still holds a queued kickoff/continuation for `goal_id`.
pub(crate) fn pending(bus: &Bus, session_id: &str, goal_id: &str) -> bool {
    crate::inbox::list(bus, session_id)
        .map(|rows| {
            rows.iter().any(|row| {
                matches!(row.kind.as_str(), "user" | "synthetic")
                    && row
                        .payload
                        .get("metadata")
                        .and_then(|m| m.get("goalID"))
                        .and_then(Value::as_str)
                        == Some(goal_id)
            })
        })
        .unwrap_or(false)
}

/// `replace(sessionID, expected, next)`: writes (or removes when `next` is `None`) only when the stored goal
/// is still the exact revision the decision was made on.
pub fn replace(
    db: &Database,
    bus: &Bus,
    session_id: &str,
    expected: &Goal,
    next: Option<&Goal>,
) -> anyhow::Result<bool> {
    let current = read(db, session_id)?;
    if !same_revision(current.as_ref(), expected) {
        return Ok(false);
    }
    write(db, bus, session_id, next)?;
    Ok(true)
}

/// `settle(sessionID, goal, status, reason)`
pub fn settle(
    db: &Database,
    bus: &Bus,
    session_id: &str,
    goal: &Goal,
    status: &str,
    reason: &str,
) -> anyhow::Result<()> {
    let next = goal.with(vec![
        ("status", json!(status)),
        ("reason", json!(reason)),
        ("updatedAt", number(next_updated_at(goal))),
    ]);
    replace(db, bus, session_id, goal, Some(&next))?;
    Ok(())
}

/// `pauseActive(sessionID, reason)`
pub fn pause_active(
    db: &Database,
    bus: &Bus,
    session_id: &str,
    reason: &str,
) -> anyhow::Result<()> {
    match read(db, session_id)? {
        Some(goal) if goal.status() == "active" => {
            settle(db, bus, session_id, &goal, "paused", reason)
        }
        _ => Ok(()),
    }
}

/// The `opencode.goal` RPC: `get {sessionID}` → `Goal.State | null`. Errors carry the RPC failure type and
/// message (`rpc.method_not_found`, `rpc.invalid_input`).
pub fn rpc(db: &Database, method: &str, input: &Value) -> Result<Value, (String, String)> {
    if method != "get" {
        return Err((
            "rpc.method_not_found".into(),
            format!("Unknown RPC method: {RPC_ID}.{method}"),
        ));
    }
    let Some(session_id) = input.get("sessionID").and_then(Value::as_str) else {
        return Err(("rpc.invalid_input".into(), invalid_input(input)));
    };
    match read(db, session_id) {
        Ok(goal) => Ok(goal.map(|g| g.encoded()).unwrap_or(Value::Null)),
        Err(error) => {
            tracing::error!(rpc = RPC_ID, method, %error, "rpc handler failed");
            Err(("rpc.internal".into(), "RPC call failed".into()))
        }
    }
}

/// The reviewer's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub verdict: String,
    pub reason: String,
    pub next_step: Option<String>,
}

/// `parseVerdict(text)`: reviewers sometimes wrap the JSON in a code fence or add a sentence around it.
pub fn parse_verdict(text: &str) -> Option<Verdict> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end < start {
        return None;
    }
    let value: Value = serde_json::from_str(&text[start..=end]).ok()?;
    let object = value.as_object()?;
    let verdict = object.get("verdict")?.as_str()?;
    if !matches!(verdict, "done" | "continue" | "blocked" | "paused" | "wait") {
        return None;
    }
    let reason = object.get("reason")?.as_str()?.to_string();
    let next_step = match object.get("next_step") {
        None => None,
        Some(v) => Some(v.as_str()?.to_string()),
    };
    Some(Verdict {
        verdict: verdict.to_string(),
        reason,
        next_step,
    })
}

/// The judge's outcome.
#[derive(Debug, Clone, PartialEq)]
enum Judged {
    Overflow,
    Verdict(Option<Verdict>),
}

/// What a `goal` command admits after writing the goal (the caller admits it through the session API).
#[derive(Debug, Clone, PartialEq)]
pub enum Admit {
    None,
    /// `ctx.session.prompt({...prompt, text, metadata, delivery})`: a kickoff that carries attachments.
    Prompt {
        text: String,
        metadata: Metadata,
    },
    /// `ctx.session.synthetic({text, description?, metadata, delivery?})`.
    Synthetic {
        text: String,
        description: Option<String>,
        metadata: Metadata,
        delivery: bool,
    },
}

fn goal_metadata(goal_id: &str) -> Metadata {
    let mut m = Metadata::new();
    m.insert("source".into(), json!("goal"));
    m.insert("goalID".into(), json!(goal_id));
    m
}

/// Background work of an idle session (`SessionIdleBackground`).
pub type Background = Vec<Value>;

// ---------------------------------------------------------------------------------- service

/// The process-wide goal plugin state.
pub struct Goals {
    /// Identifies this server process: a goal armed by an earlier process comes back paused.
    boot: String,
    /// One compaction per round when the reviewer's request is too large: session → `{goalID}:{rounds}`.
    compacted: Mutex<HashMap<String, String>>,
    /// Watchdog timers: session → (generation, task).
    timers: Mutex<HashMap<String, (u64, tokio::task::JoinHandle<()>)>>,
    generation: AtomicU64,
    /// The wait limit the watchdog sleeps for ([`WAIT_LIMIT`]; tests shorten it).
    wait: Mutex<Duration>,
}

impl Default for Goals {
    fn default() -> Self {
        Goals {
            boot: uuid::Uuid::new_v4().to_string(),
            compacted: Mutex::new(HashMap::new()),
            timers: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            wait: Mutex::new(WAIT_LIMIT),
        }
    }
}

impl Goals {
    pub fn boot(&self) -> &str {
        &self.boot
    }

    /// Test hook: how long the watchdog waits (the pause reason still names [`WAIT_LIMIT`]).
    pub fn set_wait_limit(&self, wait: Duration) {
        *self.wait.lock() = wait;
    }

    fn remove_timer(&self, session_id: &str) {
        if let Some((_, handle)) = self.timers.lock().remove(session_id) {
            handle.abort();
        }
    }
}

/// The `context` hook (primary requests): until the next continuation restates the objective, a compacted
/// history may not show it, so add it right after the first message without persisting it.
pub fn remind(db: &Database, session_id: &str, messages: &mut Vec<LlmMessage>) {
    let goal = match read(db, session_id) {
        Ok(goal) => goal,
        Err(error) => {
            tracing::warn!(%error, "failed to remind the model of the goal");
            return;
        }
    };
    let Some(goal) = goal.filter(|g| g.status() == "active") else {
        return;
    };
    let objective = objective_block(goal.objective());
    let text_of = |m: &LlmMessage| {
        m.content
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if messages
        .iter()
        .any(|m| m.role == Role::User && text_of(m).contains(&objective))
    {
        return;
    }
    // Right after the first message, the compaction summary, without persisting it. The last message carries the
    // conversation's cache point, so a reminder at the tail would move every step and no request would reuse the
    // previous one's cache.
    messages.insert(
        messages.len().min(1),
        LlmMessage::user_text(render(
            REMINDER,
            &[("objective", &escape(goal.objective()))],
        )),
    );
}

#[cfg(test)]
mod tests;

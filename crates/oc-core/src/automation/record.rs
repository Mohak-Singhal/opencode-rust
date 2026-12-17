//! Automation rows: create input, trigger/action encoding, and the SQLite row mapping.

use serde_json::{Map, Value, json};

/// `Automation.CreateInput`: the decoded request (`trigger` and `action` in their JSON forms).
#[derive(Debug, Clone, Default)]
pub struct CreateInput {
    pub session_id: Option<String>,
    pub directory: Option<String>,
    pub name: String,
    pub trigger: Value,
    pub action: Value,
    pub expires: Option<String>,
    pub timeout: Option<String>,
}

impl CreateInput {
    /// From a `CreateInput` / `Request` JSON object (already checked against its schema).
    pub fn from_value(input: &Value) -> CreateInput {
        let text = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
        CreateInput {
            session_id: text("sessionID"),
            directory: text("directory"),
            name: text("name").unwrap_or_default(),
            trigger: input.get("trigger").cloned().unwrap_or(Value::Null),
            action: input.get("action").cloned().unwrap_or(Value::Null),
            expires: text("expires"),
            timeout: text("timeout"),
        }
    }
}

pub(super) fn kind(value: &Value) -> &str {
    value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Copies `keys` of `value` in this order.
pub(super) fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut out = Map::new();
    for key in keys {
        if let Some(v) = value.get(*key) {
            out.insert((*key).into(), v.clone());
        }
    }
    Value::Object(out)
}

/// `Automation.Trigger` in schema key order.
pub fn encode_trigger(trigger: &Value) -> Value {
    match kind(trigger) {
        "at" => pick(trigger, &["type", "at", "tz"]),
        "every" => pick(trigger, &["type", "every", "tz"]),
        "cron" => pick(trigger, &["type", "cron", "tz"]),
        "event" => pick(trigger, &["type", "server", "event", "args"]),
        _ => trigger.clone(),
    }
}

/// `Automation.Action` in schema key order.
pub fn encode_action(action: &Value) -> Value {
    match kind(action) {
        "prompt" => {
            let mut out = pick(action, &["type", "prompt"]);
            if let Some(to) = action.get("to") {
                out["to"] = pick(to, &["session", "subagent"]);
            }
            out
        }
        "code" => pick(action, &["type", "code", "args"]),
        "shell" => pick(action, &["type", "command"]),
        _ => action.clone(),
    }
}

/// An `automation` row.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: String,
    pub project_id: String,
    /// The session that created it. No foreign key: deleting that session keeps the automation.
    pub session_id: Option<String>,
    /// Where it runs, recorded at creation.
    pub directory: String,
    pub name: String,
    pub trigger: Value,
    pub tz: String,
    pub action: Value,
    pub status: String,
    pub next_due_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub run_count: i64,
    pub failures: i64,
    pub last_run_at: Option<i64>,
    pub last_message_id: Option<String>,
    pub last_outcome: Option<String>,
    pub last_output: Option<String>,
    /// The loop leaves a due row alone until then, e.g. while its location has automations turned off.
    pub retry_at: Option<i64>,
    /// Code action state persisted across runs; `null` is stored as SQL NULL.
    pub state: Value,
    /// An event watch's authorizing agent and resume point.
    pub event_position: Option<Value>,
    /// Optional run duration timeout for code/shell actions (e.g. "10 minutes").
    pub timeout: Option<String>,
    pub time_created: i64,
    pub time_updated: i64,
}

pub(super) const COLUMNS: &str = "id, project_id, session_id, directory, name, \"trigger\", tz, action, status, next_due_at, expires_at, \
     run_count, failures, last_run_at, last_message_id, last_outcome, last_output, retry_at, state, event_position, \
     timeout, time_created, time_updated";

pub(super) fn json_column(text: Option<String>) -> Option<Value> {
    text.and_then(|t| serde_json::from_str(&t).ok())
}

impl Row {
    pub(super) fn read(r: &rusqlite::Row) -> rusqlite::Result<Row> {
        Ok(Row {
            id: r.get(0)?,
            project_id: r.get(1)?,
            session_id: r.get(2)?,
            directory: r.get(3)?,
            name: r.get(4)?,
            trigger: json_column(r.get(5)?).unwrap_or(Value::Null),
            tz: r.get(6)?,
            action: json_column(r.get(7)?).unwrap_or(Value::Null),
            status: r.get(8)?,
            next_due_at: r.get(9)?,
            expires_at: r.get(10)?,
            run_count: r.get(11)?,
            failures: r.get(12)?,
            last_run_at: r.get(13)?,
            last_message_id: r.get(14)?,
            last_outcome: r.get(15)?,
            last_output: r.get(16)?,
            retry_at: r.get(17)?,
            state: json_column(r.get(18)?).unwrap_or(Value::Null),
            event_position: json_column(r.get(19)?).filter(|v| !v.is_null()),
            timeout: r.get(20)?,
            time_created: r.get(21)?,
            time_updated: r.get(22)?,
        })
    }

    pub fn trigger_type(&self) -> &str {
        kind(&self.trigger)
    }

    /// `toInfo(row, running)`: `Automation.Info` JSON in schema key order (times in epoch ms);
    /// `running` is present (true) only while a run is in flight in this process.
    pub fn info(&self, running: bool) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("name".into(), json!(self.name));
        out.insert("projectID".into(), json!(self.project_id));
        if let Some(s) = &self.session_id {
            out.insert("sessionID".into(), json!(s));
        }
        out.insert("directory".into(), json!(self.directory));
        out.insert("trigger".into(), encode_trigger(&self.trigger));
        out.insert("tz".into(), json!(self.tz));
        out.insert("action".into(), encode_action(&self.action));
        if let Some(v) = self.expires_at {
            out.insert("expires".into(), json!(v));
        }
        out.insert("status".into(), json!(self.status));
        if let Some(v) = self.next_due_at {
            out.insert("nextDueAt".into(), json!(v));
        }
        out.insert("runCount".into(), json!(self.run_count));
        if let Some(v) = self.last_run_at {
            out.insert("lastRunAt".into(), json!(v));
        }
        if let Some(v) = &self.last_outcome {
            out.insert("lastOutcome".into(), json!(v));
        }
        if let Some(v) = &self.last_output {
            out.insert("lastOutput".into(), json!(v));
        }
        if let Some(v) = &self.timeout {
            out.insert("timeout".into(), json!(v));
        }
        if running {
            out.insert("running".into(), json!(true));
        }
        if !self.state.is_null() {
            out.insert("state".into(), self.state.clone());
        }
        out.insert(
            "time".into(),
            json!({ "created": self.time_created, "updated": self.time_updated }),
        );
        Value::Object(out)
    }
}

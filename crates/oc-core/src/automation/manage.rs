//! Creating, listing, pausing, resuming, running, and removing automations.

use oc_schema::types::SessionInfo;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

use super::{
    AutomationError, Automations, Invocation, ListInput, code, is_absolute, opt, shell, text, time,
};
use crate::automation::record::{COLUMNS, CreateInput, Row, kind, pick};
use crate::automation::timing::{expired, finished, following, parse_time};

#[derive(Debug, Clone, Default)]
pub struct UpdateInput {
    pub name: Option<String>,
    pub trigger: Option<Value>,
    pub action: Option<Value>,
    pub expires: Option<Option<String>>,
    pub timeout: Option<Option<String>>,
    pub state: Option<Value>,
}

fn validate_timeout(timeout: Option<&str>, action: &Value) -> Result<(), AutomationError> {
    let Some(raw) = timeout else {
        return Ok(());
    };
    if kind(action) == "prompt" {
        return Err(AutomationError::Invalid(
            "Only code and shell automations support timeout".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || time::duration_millis(trimmed).is_none_or(|ms| !ms.is_finite() || ms <= 0.0)
    {
        return Err(AutomationError::Invalid(format!("Invalid timeout: {raw}")));
    }
    Ok(())
}

impl Automations {
    /// `resolveAction`: resolves a prompt's target and checks a code action, both in the automation's directory.
    pub(super) async fn resolve_action(
        &self,
        input: &CreateInput,
        owner: Option<&SessionInfo>,
        trigger: &Value,
        directory: &str,
        project_id: &str,
        invocation: Option<&Invocation>,
    ) -> Result<Value, AutomationError> {
        let action = &input.action;
        if kind(action) == "prompt" {
            let to = match (action.get("to").filter(|t| !t.is_null()), owner) {
                (Some(to), _) => pick(to, &["session", "subagent"]),
                (None, Some(owner)) => json!({ "session": owner.id }),
                (None, None) => {
                    return Err(AutomationError::Invalid(
                        "A prompt action needs `to` when there is no session".into(),
                    ));
                }
            };
            // Another project's session is out of reach, as it is for the automation tools.
            if let Some(session) = to.get("session").and_then(Value::as_str)
                && self.session(session)?.project_id != project_id
            {
                return Err(AutomationError::Invalid(format!(
                    "Session {session} is in another project"
                )));
            }
            if let Some(subagent) = to.get("subagent").and_then(Value::as_str) {
                // The child of each run hangs off the creating session.
                let Some(owner) = owner else {
                    return Err(AutomationError::Invalid(
                        "A prompt to a subagent needs a session to be its parent".into(),
                    ));
                };
                self.subagent(owner, subagent, invocation).await?;
            }
            return Ok(
                json!({ "type": "prompt", "prompt": action.get("prompt").cloned().unwrap_or(json!("")), "to": to }),
            );
        }
        if kind(action) == "shell" {
            let Some(owner) = owner else {
                return Err(AutomationError::Invalid(
                    "A shell action needs a session".into(),
                ));
            };
            let command = action
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            shell::authorize(self, owner, &input.name, trigger, command, invocation).await?;
            return Ok(json!({ "type": "shell", "command": command }));
        }
        // Tool permissions are asked in, and checked against, the creating session.
        let Some(owner) = owner else {
            return Err(AutomationError::Invalid(
                "A code action needs a session".into(),
            ));
        };
        let mut code =
            json!({ "type": "code", "code": action.get("code").cloned().unwrap_or(json!("")) });
        if let Some(args) = action.get("args") {
            code["args"] = args.clone();
        }
        code::authorize(
            self,
            owner,
            &input.name,
            trigger,
            &code,
            invocation,
            directory,
        )
        .await?;
        Ok(code)
    }

    /// `create(input, invocation?)`: validates and authorizes, then stores the automation. Returns `Automation.Info`.
    pub async fn create(
        &self,
        input: CreateInput,
        invocation: Option<&Invocation>,
    ) -> Result<Value, AutomationError> {
        let owner = match &input.session_id {
            Some(id) => Some(self.session(id)?),
            None => None,
        };
        let directory = match (&owner, &input.directory) {
            (Some(owner), _) => owner.location.directory.clone(),
            (None, Some(directory)) => directory.clone(),
            (None, None) => self
                .app()
                .map(|a| a.global.home.display().to_string())
                .unwrap_or_default(),
        };
        if !is_absolute(&directory) {
            return Err(AutomationError::Invalid(format!(
                "Directory must be an absolute path: {directory}"
            )));
        }
        let missing = |e: AutomationError| match e {
            AutomationError::DirectoryNotFound(_) => {
                AutomationError::Invalid(format!("Directory does not exist: {directory}"))
            }
            other => other,
        };
        let config = self.settings(&directory).await.map_err(missing)?;
        if !config.enabled {
            return Err(AutomationError::Disabled);
        }
        if kind(&input.trigger) == "event" {
            let (Some(owner), Some(invocation)) = (&owner, invocation) else {
                return Err(AutomationError::Invalid(
                    "Create an event automation from a tool call in a local session".into(),
                ));
            };
            if owner.location.workspace_id.is_some() {
                return Err(AutomationError::Invalid(
                    "Create an event automation from a tool call in a local session".into(),
                ));
            }
            self.authorize_watch(owner, invocation, &input, &directory)
                .await
                .map_err(missing)?;
        }
        let tz = if kind(&input.trigger) == "event" {
            None
        } else {
            input
                .trigger
                .get("tz")
                .and_then(Value::as_str)
                .map(String::from)
        };
        let zone = Self::resolve_zone(tz.or(config.timezone.clone()).as_deref())?;
        let now = self.clock.now();
        let (trigger, due) = Self::first_due(&input.trigger, &input.action, &zone, now)?;
        let expires_at = match &input.expires {
            None => None,
            Some(expires) => Some(
                parse_time(expires, &zone, now)
                    .ok_or_else(|| AutomationError::Invalid(format!("Invalid time: {expires}")))?,
            ),
        };
        if expires_at.is_some_and(|e| due.unwrap_or(now) > e) {
            return Err(AutomationError::Invalid(
                "The automation expires before it first runs".into(),
            ));
        }
        let project_id = match &owner {
            Some(owner) => owner.project_id.clone(),
            None => {
                let app = self
                    .app()
                    .ok_or_else(|| AutomationError::Other("The server is shutting down".into()))?;
                crate::project::resolve_and_persist(&app.bus, std::path::Path::new(&directory))
                    .await
                    .map_err(|e| AutomationError::Other(e.to_string()))?
                    .id
            }
        };
        let action = self
            .resolve_action(
                &input,
                owner.as_ref(),
                &trigger,
                &directory,
                &project_id,
                invocation,
            )
            .await
            .map_err(missing)?;
        validate_timeout(input.timeout.as_deref(), &action)?;

        let id = oc_schema::id::ascending("aut");
        let event_position = (kind(&trigger) == "event")
            .then(|| invocation.map(|i| json!({ "agent": i.agent })))
            .flatten();
        let values: Vec<(&str, Sql)> = vec![
            ("id", Sql::Text(id.clone())),
            ("project_id", Sql::Text(project_id)),
            (
                "session_id",
                owner
                    .as_ref()
                    .map(|o| Sql::Text(o.id.clone()))
                    .unwrap_or(Sql::Null),
            ),
            ("directory", Sql::Text(directory.clone())),
            ("name", Sql::Text(input.name.clone())),
            ("trigger", Sql::Text(trigger.to_string())),
            (
                "event_position",
                event_position
                    .map(|p| Sql::Text(p.to_string()))
                    .unwrap_or(Sql::Null),
            ),
            ("tz", Sql::Text(time::zone_to_string(&zone))),
            ("action", Sql::Text(action.to_string())),
            ("next_due_at", opt(due)),
            ("expires_at", opt(expires_at)),
            ("timeout", input.timeout.map(Sql::Text).unwrap_or(Sql::Null)),
            ("time_created", Sql::Integer(now)),
            ("time_updated", Sql::Integer(now)),
        ];
        let columns: Vec<String> = values.iter().map(|(k, _)| format!("\"{k}\"")).collect();
        let marks: Vec<&str> = values.iter().map(|_| "?").collect();
        let sql = format!(
            "INSERT INTO automation ({}) VALUES ({}) RETURNING {COLUMNS}",
            columns.join(", "),
            marks.join(", ")
        );
        let params: Vec<Sql> = values.into_iter().map(|(_, v)| v).collect();
        let row = self
            .db
            .with(|c| c.query_row(&sql, rusqlite::params_from_iter(params), Row::read))
            .map_err(|e| AutomationError::Other(e.to_string()))?;
        self.doorbell.open();
        Ok(self.info(&row))
    }

    /// `list({sessionID, projectID, directory})`: oldest first, leaving out automations whose directory has
    /// automations off. A session filter needs that session and automations on where it lives; a directory filter
    /// must be absolute and needs them on there, and matches automations of the project that owns the directory or
    /// that ran in it.
    pub async fn list(&self, input: &ListInput) -> Result<Vec<Value>, AutomationError> {
        if let Some(id) = &input.session_id {
            let session = self.session(id)?;
            if !self.visible(&session.location.directory).await {
                return Err(AutomationError::Disabled);
            }
        }
        let directory = input.directory.as_deref();
        if let Some(directory) = directory {
            if !is_absolute(directory) {
                return Err(AutomationError::Invalid(format!(
                    "Directory must be an absolute path: {directory}"
                )));
            }
            if !self.visible(directory).await {
                return Err(AutomationError::Disabled);
            }
        }
        // Reading ownership must not record a project for a folder that was only asked about.
        let owner = match directory {
            Some(directory) => Some(
                crate::project::resolve(std::path::Path::new(directory))
                    .await
                    .id,
            ),
            None => None,
        };
        // A deleted folder may no longer resolve to its project, so also match automations that ran there.
        let matching: Vec<Row> = self
            .rows(input)
            .into_iter()
            .filter(|row| {
                directory.is_none()
                    || owner.as_deref() == Some(row.project_id.as_str())
                    || Some(row.directory.as_str()) == directory
            })
            .collect();
        let mut shown = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::new();
        for row in &matching {
            if seen.insert(row.directory.clone()) && self.visible(&row.directory).await {
                shown.insert(row.directory.clone());
            }
        }
        Ok(matching
            .iter()
            .filter(|row| shown.contains(&row.directory))
            .map(|row| self.info(row))
            .collect())
    }

    pub fn rows(&self, input: &ListInput) -> Vec<Row> {
        self.db
            .with(|c| {
                let mut filters = Vec::new();
                let mut params = Vec::new();
                if let Some(s) = &input.session_id {
                    filters.push("session_id = ?");
                    params.push(s.clone());
                }
                if let Some(p) = &input.project_id {
                    filters.push("project_id = ?");
                    params.push(p.clone());
                }
                let filter = if filters.is_empty() {
                    String::new()
                } else {
                    format!("WHERE {}", filters.join(" AND "))
                };
                let mut stmt = c.prepare(&format!(
                    "SELECT {COLUMNS} FROM automation {filter} ORDER BY time_created ASC, id ASC"
                ))?;
                stmt.query_map(rusqlite::params_from_iter(params), Row::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default()
    }

    /// `get(id)`: fails with `Disabled` where the automation's directory has automations off.
    pub async fn get(&self, id: &str) -> Result<Value, AutomationError> {
        let row = self.find_visible(id).await?;
        Ok(self.info(&row))
    }

    /// `update(id, input)`: updates fields in place while keeping the automation's id and history.
    pub async fn update(&self, id: &str, input: UpdateInput) -> Result<Value, AutomationError> {
        let row = self.find_visible(id).await?;
        let owner = match &row.session_id {
            Some(sid) => Some(self.session(sid)?),
            None => None,
        };
        let now = self.clock.now();
        let name = input.name.unwrap_or_else(|| row.name.clone());
        let raw_action = input.action.clone().unwrap_or_else(|| row.action.clone());
        let (trigger, tz, next_due_at) = match input.trigger {
            None => (row.trigger.clone(), row.tz.clone(), row.next_due_at),
            Some(raw_trigger) => {
                if kind(&raw_trigger) == "event" && kind(&row.trigger) != "event" {
                    return Err(AutomationError::Invalid(
                        "Create an event automation from a tool call in a local session".into(),
                    ));
                }
                let tz_opt = if kind(&raw_trigger) == "event" {
                    None
                } else {
                    raw_trigger
                        .get("tz")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or_else(|| Some(row.tz.clone()))
                };
                let zone = Self::resolve_zone(tz_opt.as_deref())?;
                let (t, due) = Self::first_due(&raw_trigger, &raw_action, &zone, now)?;
                (t, time::zone_to_string(&zone), due)
            }
        };
        let action = if input.action.is_some() {
            let synth = CreateInput {
                session_id: row.session_id.clone(),
                directory: Some(row.directory.clone()),
                name: name.clone(),
                trigger: trigger.clone(),
                action: raw_action,
                expires: None,
                timeout: None,
            };
            self.resolve_action(
                &synth,
                owner.as_ref(),
                &trigger,
                &row.directory,
                &row.project_id,
                None,
            )
            .await?
        } else {
            row.action.clone()
        };
        let timeout = match input.timeout {
            None => row.timeout.clone(),
            Some(None) => None,
            Some(Some(t)) => Some(t),
        };
        validate_timeout(timeout.as_deref(), &action)?;
        let expires_at =
            match input.expires {
                None => row.expires_at,
                Some(None) => None,
                Some(Some(expires)) => {
                    let zone = Self::resolve_zone(Some(&tz))?;
                    Some(parse_time(&expires, &zone, now).ok_or_else(|| {
                        AutomationError::Invalid(format!("Invalid time: {expires}"))
                    })?)
                }
            };
        if expires_at.is_some_and(|e| next_due_at.unwrap_or(now) > e) {
            return Err(AutomationError::Invalid(
                "The automation expires before it next runs".into(),
            ));
        }
        let state = input.state.unwrap_or_else(|| row.state.clone());
        let status = if row.status == "done" && kind(&trigger) != "event" && next_due_at.is_some() {
            "active".to_string()
        } else {
            row.status.clone()
        };
        let state_text = if state.is_null() {
            None
        } else {
            Some(state.to_string())
        };
        let trigger_changed = trigger != row.trigger;
        self.db
            .with(|c| {
                c.execute(
                    "UPDATE automation SET name = ?, \"trigger\" = ?, tz = ?, action = ?, status = ?, next_due_at = ?, expires_at = ?, timeout = ?, state = ?, time_updated = ? WHERE id = ?",
                    rusqlite::params![
                        name,
                        trigger.to_string(),
                        tz,
                        action.to_string(),
                        status,
                        next_due_at,
                        expires_at,
                        timeout,
                        state_text,
                        now,
                        id,
                    ],
                )
            })
            .map_err(|e| AutomationError::Other(e.to_string()))?;
        if trigger_changed {
            self.remove_watch(id);
        }
        self.doorbell.open();
        let updated = self.find(id)?;
        Ok(self.info(&updated))
    }

    pub async fn pause(&self, id: &str) -> Result<Value, AutomationError> {
        let row = self.find_visible(id).await?;
        if row.status != "active" {
            return Ok(self.info(&row));
        }
        let now = self.clock.now();
        let _ = self.db.with(|c| {
            c.execute("UPDATE automation SET status = 'paused', time_updated = ? WHERE id = ? AND status = 'active'", rusqlite::params![now, id])
        });
        if row.trigger_type() == "event" {
            self.remove_watch(id);
        }
        let row = self.find(id)?;
        Ok(self.info(&row))
    }

    pub async fn resume(&self, id: &str) -> Result<Value, AutomationError> {
        let row = self.find_visible(id).await?;
        if row.status != "paused" {
            return Ok(self.info(&row));
        }
        let now = self.clock.now();
        // An `at` that fell due while paused runs once, late, unless it has expired; a repeating automation resumes
        // at its next slot.
        let next = match row.next_due_at {
            None => None,
            Some(due) if due > now => Some(due),
            Some(due) => {
                Some(following(&row.trigger, &row.tz, row.next_due_at, now).unwrap_or(due))
            }
        };
        let done = (row.trigger_type() != "event"
            && (next.is_none() || finished(row.expires_at, next)))
            || expired(row.expires_at, now);
        let _ = self.db.with(|c| {
            c.execute(
                "UPDATE automation SET status = ?, next_due_at = ?, failures = 0, retry_at = NULL, time_updated = ? WHERE id = ? AND status = 'paused'",
                rusqlite::params![if done { "done" } else { "active" }, if done { None } else { next }, now, id],
            )
        });
        self.doorbell.open();
        let row = self.find(id)?;
        Ok(self.info(&row))
    }

    /// Run an active timer automation once without moving its next scheduled slot.
    pub async fn run_now(&self, id: &str) -> Result<Value, AutomationError> {
        let row = self.find_visible(id).await?;
        if row.status != "active" {
            return Err(AutomationError::Invalid(
                "Resume the automation before running it".into(),
            ));
        }
        if row.trigger_type() == "event" {
            return Err(AutomationError::Invalid(
                "An event automation runs only when its event arrives".into(),
            ));
        }
        let now = self.clock.now();
        match self.run_action(&row, now, None, true).await {
            Ok(()) => {}
            Err(AutomationError::DirectoryNotFound(directory)) => {
                self.pause_with(
                    &row,
                    now,
                    &format!("Directory no longer exists: {directory}"),
                );
            }
            Err(error) => {
                self.settle(
                    &row,
                    &[
                        ("last_outcome", text("failed")),
                        (
                            "last_output",
                            Sql::Text(code::bounded_output(&error.message())),
                        ),
                        ("time_updated", Sql::Integer(now)),
                    ],
                    false,
                );
            }
        }
        self.find(id).map(|row| self.info(&row))
    }

    pub async fn remove(&self, id: &str) -> Result<(), AutomationError> {
        self.find_visible(id).await?;
        let _ = self
            .db
            .with(|c| c.execute("DELETE FROM automation WHERE id = ?", [id]));
        self.remove_watch(id);
        Ok(())
    }
}

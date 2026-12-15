//! Automation action execution (split from `run` for size): dispatch to
//! prompt/code/shell actions (a second `impl Automations` block).

use std::path::Path;

use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

use super::super::record::{Row, kind};
use super::super::{
    AutomationError, Automations, LATE_AFTER, Values, code, event, json_sql, shell, text,
};
use super::delivery_summary;

impl Automations {
    /// `runAction(row, now, event?)`: an invalid target or policy pauses the automation with the reason.
    pub(in super::super) async fn run_action(
        &self,
        row: &Row,
        now: i64,
        event: Option<&event::Message>,
        manual: bool,
    ) -> Result<(), AutomationError> {
        // Shell runs count as in flight from launch until their forked completion
        // watcher settles (`run_shell` owns the decrement); other actions are
        // awaited here, so the count drops when they finish (upstream `running()`).
        let shell = kind(&row.action) == "shell";
        if !shell {
            self.inflight_enter(&row.id);
        }
        let result = self.run_action_inner(row, now, event, manual).await;
        if !shell {
            Self::inflight_leave(&self.inflight, &row.id);
        }
        match result {
            Err(AutomationError::Invalid(reason)) if !manual => {
                self.pause_with(row, now, &reason);
                Ok(())
            }
            other => other,
        }
    }

    /// `runShell(row, action, now, event?)`: starts the command and advances the automation on launch; its result is
    /// recorded when it exits.
    pub(super) async fn run_shell(
        &self,
        row: &Row,
        now: i64,
        event: Option<&event::Message>,
        manual: bool,
    ) -> Result<(), AutomationError> {
        let run = row.run_count + 1;
        let Some(owner) = row.session_id.as_deref().and_then(|id| self.existing(id)) else {
            self.pause_with(
                row,
                now,
                "The session that authorized this command no longer exists",
            );
            return Ok(());
        };
        let missing = || format!("Directory no longer exists: {}", row.directory);
        // The saved location may still be cached after its directory is removed.
        if !Path::new(&row.directory).is_dir() {
            self.pause_with(row, now, &missing());
            return Ok(());
        }
        let command = row
            .action
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let started = shell::start(self, &owner, &row.project_id, &command, &row.directory).await;
        if matches!(started, Err(AutomationError::DirectoryNotFound(_))) {
            self.pause_with(row, now, &missing());
            return Ok(());
        }
        // Advance on launch, so the next timer slot or event can start before this command exits.
        let mut values = vec![
            ("run_count", Sql::Integer(run)),
            ("last_run_at", Sql::Integer(now)),
            ("retry_at", Sql::Null),
        ];
        values.extend(Self::advance(row, now, false, event, manual));
        values.push(("time_updated", Sql::Integer(now)));
        self.settle(row, &values, true);
        // `running(row.id, …)` wraps the forked effect upstream: the count is
        // incremented before the fork, so a `run` response always observes the
        // in-flight shell even when the command exits immediately.
        self.inflight_enter(&row.id);
        let id = row.id.clone();
        let this = self.this.clone();
        let inflight = self.inflight.clone();
        let finish = async move {
            let (output, fired) = match started {
                Ok(started) => started.wait().await,
                Err(error) => (error.message(), false),
            };
            if let Some(me) = this.upgrade() {
                // A late completion must not replace a newer run's result or the reason the automation paused.
                let result = me.db.with(|c| {
                    c.execute(
                        "UPDATE automation SET last_outcome = ?, last_output = ?, time_updated = ? WHERE id = ? AND run_count = ? AND status != 'paused'",
                        rusqlite::params![if fired { "fired" } else { "failed" }, code::bounded_output(&output), me.clock.now(), id, run],
                    )
                });
                if let Err(e) = result {
                    tracing::error!(automation = %id, error = %e, "automation update failed");
                }
            }
            Self::inflight_leave(&inflight, &id);
        };
        tokio::spawn(finish);
        Ok(())
    }

    pub(super) async fn run_action_inner(
        &self,
        row: &Row,
        now: i64,
        event: Option<&event::Message>,
        manual: bool,
    ) -> Result<(), AutomationError> {
        let action = &row.action;
        if kind(action) == "shell" {
            return self.run_shell(row, now, event, manual).await;
        }
        let due = if manual {
            now
        } else {
            row.next_due_at.unwrap_or(now)
        };
        let late = now - due >= LATE_AFTER;

        if kind(action) == "prompt" {
            return self.run_prompt_action(row, now, event, manual, late).await;
        }
        self.run_code_action(row, now, event, manual, late).await
    }

    /// A `prompt` action: delivers the (event) prompt to its target session or subagent.
    async fn run_prompt_action(
        &self,
        row: &Row,
        now: i64,
        event: Option<&event::Message>,
        manual: bool,
        late: bool,
    ) -> Result<(), AutomationError> {
        let action = &row.action;
        let prompt = action
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let prompt = match event {
            Some(message) => event::prompt(prompt, message),
            None => prompt.to_string(),
        };
        if event.is_some() && prompt.len() > 32_768 {
            return Err(AutomationError::Invalid(
                "Event prompt exceeds 32 KiB".into(),
            ));
        }
        let to = action.get("to").cloned().unwrap_or(Value::Null);
        let target = self.prompt_target(row, &to).await?;
        // Only an unchanging timer prompt can be coalesced. Re-wake it in case the first wake was lost.
        if event.is_none()
            && to.get("session").is_some()
            && let Some(last) = &row.last_message_id
            && self.pending(last)
        {
            self.wake(&target);
            let mut values = vec![("last_outcome", text("skipped")), ("retry_at", Sql::Null)];
            values.extend(Self::advance(row, self.clock.now(), false, None, manual));
            values.push(("time_updated", Sql::Integer(now)));
            self.settle(row, &values, false);
            return Ok(());
        }
        let summary = delivery_summary(&target, to.get("subagent").is_some());
        self.admit(
            row,
            now,
            late,
            &target,
            &prompt,
            vec![("last_output", Sql::Text(summary))],
            false,
            event,
            manual,
        )
        .await
    }

    /// A `code` action: runs its script as the owning session and delivers what it asks to send.
    async fn run_code_action(
        &self,
        row: &Row,
        now: i64,
        event: Option<&event::Message>,
        manual: bool,
        late: bool,
    ) -> Result<(), AutomationError> {
        let action = &row.action;
        // The tools were authorized for the creating session's agent and permissions, so a run needs that session.
        let Some(owner) = row.session_id.as_deref().and_then(|id| self.existing(id)) else {
            self.pause_with(
                row,
                now,
                "The session that authorized this automation's tools no longer exists",
            );
            return Ok(());
        };
        if owner.project_id != row.project_id {
            self.pause_with(
                row,
                now,
                "The session that authorized this automation's tools moved to another project",
            );
            return Ok(());
        }
        let input = code::RunInput {
            automation_id: row.id.clone(),
            message_id: format!("msg_{}_{}", row.id, row.run_count + 1),
            state: row.state.clone(),
            now,
            runs: row.run_count,
            event: event.map(event::input),
        };
        let outcome = code::run(self, &owner, action, input, &row.directory).await?;
        let (state, done, send, output) = match outcome {
            code::Outcome::Failed { error, output } => {
                self.code_failed(row, &error, output.as_deref(), event, manual);
                return Ok(());
            }
            code::Outcome::Skipped { error } => {
                let mut values = vec![
                    ("last_outcome", text("skipped")),
                    ("last_output", Sql::Text(format!("skipped: {error}"))),
                    ("retry_at", Sql::Null),
                ];
                values.extend(Self::advance(row, self.clock.now(), false, event, manual));
                values.push(("time_updated", Sql::Integer(now)));
                self.settle(row, &values, false);
                return Ok(());
            }
            code::Outcome::Ok {
                state,
                done,
                send,
                output,
            } => (state, done, send, output),
        };
        let mut values: Values<'static> = Vec::new();
        if let Some(state) = &state {
            values.push(("state", json_sql(state)));
        }
        values.push(("failures", Sql::Integer(0)));
        let Some(send) = send else {
            values.push((
                "last_output",
                output.clone().map(Sql::Text).unwrap_or(Sql::Null),
            ));
            self.complete(row, now, late, values, done, event, manual);
            return Ok(());
        };
        let to = match &send.subagent {
            Some(agent) => {
                let mut target = json!({ "subagent": agent });
                if let Some(model) = &send.model {
                    target["model"] = json!(model);
                }
                target
            }
            None => json!({ "session": owner.id }),
        };
        let sent = async {
            let target = self.prompt_target(row, &to).await?;
            let summary = delivery_summary(&target, send.subagent.is_some());
            let mut values = values.clone();
            values.push((
                "last_output",
                Sql::Text(code::handoff_output(&summary, output.as_deref())),
            ));
            self.admit(
                row,
                now,
                late,
                &target,
                &send.prompt,
                values,
                done,
                event,
                manual,
            )
            .await
        }
        .await;
        if let Err(error) = sent {
            if matches!(
                error,
                AutomationError::Invalid(_) | AutomationError::DirectoryNotFound(_)
            ) || event.is_some()
            {
                self.pause_with(row, now, &error.message());
            } else {
                self.code_failed(row, &error.message(), output.as_deref(), event, manual);
            }
        }
        Ok(())
    }
}

//! Running an automation's action: prompt and subagent targets, shell and code actions, admission, and completion.

use std::path::Path;

use oc_schema::types::SessionInfo;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

use super::{
    AutomationError, Automations, DISABLED_RETRY, Invocation, LATE_AFTER, Values, code, event,
    json_sql, matches_author, opt, run_session_id, shell, text,
};
use crate::automation::record::{Row, kind};
use crate::automation::timing::{expired, finished, following};
use crate::permission::{AssertInput, PermissionError};

/// `Model.resolveRef`: a requested subagent model must be an available chat model and its optional variant must
/// exist. The second list contains the non-chat model types so errors can explain why they cannot run subagents.
pub(super) fn resolve_prompt_model(
    input: &str,
    available: &[&oc_ai::catalog::types::ModelInfo],
    other: &[&oc_ai::catalog::types::ModelInfo],
) -> Result<oc_schema::ModelRef, AutomationError> {
    let reference = oc_tools::tools::subagent::parse_model(input).ok_or_else(|| {
        AutomationError::Invalid(format!(
            "Invalid model \"{input}\". Use \"providerID/modelID\" or \"providerID/modelID#variant\"."
        ))
    })?;
    let model = available
        .iter()
        .copied()
        .find(|model| model.provider_id == reference.provider_id && model.id == reference.id);
    let Some(model) = model else {
        let other = other
            .iter()
            .copied()
            .find(|model| model.provider_id == reference.provider_id && model.id == reference.id);
        let reason = match other.and_then(|model| model.kind.as_deref()) {
            Some("image") => format!(
                "Model \"{}/{}\" is an image model; subagents need a chat model. Use the models tool to find one.",
                reference.provider_id, reference.id
            ),
            Some("video") => format!(
                "Model \"{}/{}\" is a video model; subagents need a chat model. Use the models tool to find one.",
                reference.provider_id, reference.id
            ),
            Some("decision") => format!(
                "Model \"{}/{}\" is a decision model; subagents need a chat model. Use the models tool to find one.",
                reference.provider_id, reference.id
            ),
            _ => format!(
                "Model \"{}/{}\" is not available. Use the models tool to see what is available.",
                reference.provider_id, reference.id
            ),
        };
        return Err(AutomationError::Invalid(reason));
    };
    if let Some(variant) = reference.variant.as_deref()
        && model.variant(variant).is_none()
    {
        let reason = if model.variants.is_empty() {
            format!(
                "Model \"{}/{}\" has no variants. Omit the variant.",
                reference.provider_id, reference.id
            )
        } else {
            let variants = model
                .variants
                .iter()
                .map(|variant| variant.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Variant \"{variant}\" is not available for \"{}/{}\". Available: {variants}.",
                reference.provider_id, reference.id
            )
        };
        return Err(AutomationError::Invalid(reason));
    }
    Ok(reference)
}

pub(super) fn delivery_summary(session_id: &str, subagent: bool) -> String {
    format!(
        "{} {session_id}",
        if subagent {
            "Started subagent"
        } else {
            "Prompted"
        }
    )
}

impl Automations {
    /// `advance(row, ended, done, event?)`: a successful run's cursor or next timer. A slow timer skips slots it missed
    /// while running.
    pub(super) fn advance(
        row: &Row,
        ended: i64,
        done: bool,
        event: Option<&event::Message>,
        manual: bool,
    ) -> Values<'static> {
        if manual {
            return if done {
                vec![("status", text("done")), ("next_due_at", Sql::Null)]
            } else {
                Vec::new()
            };
        }
        if let (Some(event), Some(Value::Object(position))) = (event, &row.event_position) {
            let mut position = position.clone();
            position.insert("cursor".into(), json!(event.cursor));
            position.remove("id");
            let mut values = Vec::new();
            if done {
                values.push(("status", text("done")));
            }
            values.push((
                "event_position",
                Sql::Text(Value::Object(position).to_string()),
            ));
            return values;
        }
        let next = following(&row.trigger, &row.tz, row.next_due_at, ended);
        if done || finished(row.expires_at, next) {
            vec![("status", text("done")), ("next_due_at", Sql::Null)]
        } else {
            vec![("next_due_at", opt(next))]
        }
    }

    /// `subagent(owner, id, invocation?)`: the agent a run's child starts with, if `owner` could start it with the
    /// subagent tool: not hidden, not primary-only, within the depth limit and already allowed in the owner's
    /// current location. The tools authorized when the automation was created do not grant permission to start a
    /// child.
    pub(super) async fn subagent(
        &self,
        owner: &SessionInfo,
        id: &str,
        invocation: Option<&Invocation>,
    ) -> Result<(crate::agent::Agent, crate::runner::CheckEnv), AutomationError> {
        let env = self.env(owner, &owner.location.directory).await?;
        if env.location.project.id != owner.project_id {
            return Err(AutomationError::Invalid(
                "The creating session's location is no longer in its project".into(),
            ));
        }
        // `SubagentDepth.reached`: the configured limit if another generation of children would exceed it.
        let limit = oc_config::fold::subagent_depth(&env.location.entries);
        let mut current = owner.clone();
        let mut reached = true;
        for _ in 0..limit {
            let Some(parent) = current.parent_id.clone() else {
                reached = false;
                break;
            };
            current = self
                .session(&parent)
                .map_err(|e| AutomationError::Other(e.message()))?;
        }
        if reached {
            return Err(AutomationError::Invalid(format!(
                "Subagent depth limit reached ({limit})"
            )));
        }
        let Some(agent) = env.agents.select(Some(id)).cloned() else {
            return Err(AutomationError::Invalid(format!("Unknown subagent: {id}")));
        };
        if agent.hidden {
            return Err(AutomationError::Invalid(format!("Subagent {id} is hidden")));
        }
        if agent.mode == crate::agent::Mode::Primary {
            return Err(AutomationError::Invalid(format!(
                "Agent {id} is primary-only"
            )));
        }
        let Some(creator) = env.agents.select(owner.agent.as_deref()).cloned() else {
            return Err(AutomationError::Invalid(format!(
                "Creating session's agent not found: {}",
                owner.agent.as_deref().unwrap_or("(default)")
            )));
        };
        if let Some(invocation) = invocation
            && !matches_author(owner, Some(&creator.id), invocation)
        {
            return Err(AutomationError::Invalid(
                "Create the automation with the session's current agent".into(),
            ));
        }
        let app = self.app().ok_or(AutomationError::Declined)?;
        let input = AssertInput {
            id: None,
            session_id: invocation
                .map(|i| i.session_id.clone())
                .unwrap_or_else(|| owner.id.clone()),
            action: "subagent".into(),
            resources: vec![agent.id.clone()],
            save: None,
            metadata: None,
            source: invocation.map(|i| i.source.clone()),
            agent: Some(
                invocation
                    .map(|i| i.agent.clone())
                    .unwrap_or_else(|| creator.id.clone()),
            ),
        };
        // Only consulted for an ask. Never borrow an ambient grant, even if a hook turned a config allow into an ask.
        let deny = vec![oc_schema::types::PermissionRule {
            action: "subagent".into(),
            resource: "*".into(),
            effect: oc_schema::types::Effect::Deny,
        }];
        match crate::permission::unattended(deny, app.permissions.assert(input)).await {
            Ok(()) => Ok((agent, env)),
            Err(blocked @ PermissionError::Blocked { .. }) => Err(AutomationError::Invalid(
                format!("Cannot start subagent {id}: {blocked}"),
            )),
            Err(other) => Err(AutomationError::from_permission(other)),
        }
    }

    /// `promptTarget(row, to)`: the session a prompt goes to; a `{subagent}` target starts this run's child.
    pub(super) async fn prompt_target(
        &self,
        row: &Row,
        to: &Value,
    ) -> Result<String, AutomationError> {
        if let Some(session) = to.get("session").and_then(Value::as_str) {
            let Some(target) = self.existing(session) else {
                return Err(AutomationError::Invalid(format!(
                    "Target session {session} no longer exists"
                )));
            };
            if target.project_id != row.project_id {
                return Err(AutomationError::Invalid(format!(
                    "Target session {session} moved to another project"
                )));
            }
            return Ok(target.id);
        }
        let subagent = to
            .get("subagent")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // The child hangs off the creating session, so a run needs that session.
        let Some(owner) = row.session_id.as_deref().and_then(|id| self.existing(id)) else {
            return Err(AutomationError::Invalid(
                "The session that created this automation no longer exists".into(),
            ));
        };
        if owner.project_id != row.project_id {
            return Err(AutomationError::Invalid(
                "The session that created this automation moved to another project".into(),
            ));
        }
        let (agent, env) = self.subagent(&owner, subagent, None).await?;
        let model = match to.get("model") {
            None => agent.model.clone().or_else(|| owner.model.clone()),
            Some(Value::String(input)) => {
                let engine = self.runner()?;
                let catalog = engine
                    .models
                    .catalog_at(&env.location.entries, Some(&env.location.key))
                    .await
                    .map_err(|error| AutomationError::Other(error.to_string()))?;
                let other_types = vec![
                    "image".to_string(),
                    "video".to_string(),
                    "decision".to_string(),
                ];
                Some(resolve_prompt_model(
                    input,
                    &catalog.available_models(),
                    &catalog.available_models_of(&other_types),
                )?)
            }
            Some(_) => {
                return Err(AutomationError::Invalid(
                    "Target model must be a model reference string".into(),
                ));
            }
        };
        let app = self
            .app()
            .ok_or_else(|| AutomationError::Other("The server is shutting down".into()))?;
        // The id is derived from the run too, so a retry adopts the child it already started instead of leaking one.
        // Like the subagent tool's children it inherits the parent's location and permissions, but it reports to no
        // one.
        let child = app
            .sessions
            .create(crate::session::CreateInput {
                id: Some(run_session_id(&row.id, row.run_count + 1)),
                parent_id: Some(owner.id.clone()),
                agent: Some(agent.id.clone()),
                model,
                title: Some(row.name.clone()),
                ..Default::default()
            })
            .await
            .map_err(|e| AutomationError::Other(e.to_string()))?;
        // Session.create adopts an existing ID, even if its caller requested a different parent or agent.
        if child.parent_id.as_deref() != Some(owner.id.as_str())
            || child.agent.as_deref() != Some(agent.id.as_str())
            || child.project_id != row.project_id
        {
            return Err(AutomationError::Invalid(format!(
                "Run child {} has a different parent, agent or project",
                child.id
            )));
        }
        if child.location != owner.location {
            return Err(AutomationError::Invalid(format!(
                "Run child {} is no longer in the creator's location",
                child.id
            )));
        }
        if child.permissions != owner.permissions {
            return Err(AutomationError::Invalid(format!(
                "Run child {} no longer matches the creator's permissions",
                child.id
            )));
        }
        Ok(child.id)
    }

    /// `codeFailed(row, outcome)`: failed runs keep their state and advance to the next scheduled slot.
    pub(super) fn code_failed(
        &self,
        row: &Row,
        error: &str,
        output: Option<&str>,
        event: Option<&event::Message>,
        manual: bool,
    ) {
        let ended = self.clock.now();
        // Preserve the diagnostic even when logs alone would fill the budget.
        let reason = match output {
            None => error.to_string(),
            Some(output) => format!("{error}\n{output}"),
        };
        let mut values = vec![
            ("failures", Sql::Integer(row.failures + 1)),
            ("last_outcome", text("failed")),
            ("last_output", Sql::Text(code::bounded_output(&reason))),
            ("retry_at", Sql::Null),
        ];
        values.extend(Self::advance(row, ended, false, event, manual));
        values.push(("time_updated", Sql::Integer(ended)));
        self.settle(row, &values, false);
    }

    /// `admit(sessionID, text, values, done)`: admits the prompt through the session API, then commits the run.
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn admit(
        &self,
        row: &Row,
        now: i64,
        late: bool,
        session_id: &str,
        prompt: &str,
        mut values: Values<'static>,
        done: bool,
        event: Option<&event::Message>,
        manual: bool,
    ) -> Result<(), AutomationError> {
        let run = row.run_count + 1;
        let code = kind(&row.action) == "code";
        // A code action's unsuffixed ID identifies its tool calls, not its returned prompt.
        let id = format!("msg_{}_{run}{}", row.id, if code { "_send" } else { "" });
        let mut automation = Map::new();
        automation.insert("id".into(), json!(row.id));
        automation.insert("name".into(), json!(row.name));
        automation.insert("run".into(), json!(run));
        automation.insert(
            "dueAt".into(),
            json!(if manual {
                now
            } else {
                row.next_due_at.unwrap_or(now)
            }),
        );
        automation.insert("late".into(), json!(late));
        let mut metadata = Map::new();
        metadata.insert("automation".into(), Value::Object(automation));
        let prompter = self
            .prompter
            .get()
            .cloned()
            .ok_or_else(|| AutomationError::Other("Session runner is not available".into()))?;
        prompter
            .prompt(
                session_id.to_string(),
                id.clone(),
                prompt.to_string(),
                metadata,
            )
            .await?;
        values.push(("last_message_id", Sql::Text(id)));
        self.complete(row, now, late, values, done, event, manual);
        Ok(())
    }

    /// `complete(values, done)`: commits the action result and advances the timer together, only after any
    /// handoff is durable.
    // reason: each parameter is an independent input; a parameter struct would only rename them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn complete(
        &self,
        row: &Row,
        now: i64,
        late: bool,
        mut values: Values<'static>,
        done: bool,
        event: Option<&event::Message>,
        manual: bool,
    ) {
        let ended = self.clock.now();
        let code = kind(&row.action) == "code";
        values.push(("run_count", Sql::Integer(row.run_count + 1)));
        values.push(("last_run_at", Sql::Integer(now)));
        values.push(("last_outcome", text(if late { "late" } else { "fired" })));
        values.push(("retry_at", Sql::Null));
        values.extend(Self::advance(row, ended, done, event, manual));
        values.push(("time_updated", Sql::Integer(if code { ended } else { now })));
        self.settle(row, &values, true);
    }

    /// `runAction(row, now, event?)`: an invalid target or policy pauses the automation with the reason.
    pub(super) async fn run_action(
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

    /// `runDue(row, now)`: runs one due automation, after the checks both kinds of action share: leadership,
    /// expiry and the flag.
    pub(super) async fn run_due(&self, row: &Row, now: i64) -> Result<(), AutomationError> {
        let Some(due) = row.next_due_at else {
            return Ok(());
        };
        // Claimed for each run, not once per tick: the lease may have passed to another process since the tick began.
        if !self.claim_leader(now) {
            return Ok(());
        }
        // A slot that only comes up late, after the automation expired (downtime, a retry), never runs.
        if expired(row.expires_at, now) && now - due >= LATE_AFTER {
            self.settle(
                row,
                &[
                    ("status", text("done")),
                    ("next_due_at", Sql::Null),
                    ("last_outcome", text("expired")),
                    ("retry_at", Sql::Null),
                    ("time_updated", Sql::Integer(now)),
                ],
                false,
            );
            return Ok(());
        }
        if !self.settings(&row.directory).await?.enabled {
            // Reading the flag boots the location, so check again in an hour rather than every tick. The row keeps
            // its due time, so once the flag is back on it catches up like any missed slot.
            self.settle(
                row,
                &[
                    ("last_outcome", text("disabled")),
                    ("retry_at", Sql::Integer(now + DISABLED_RETRY)),
                    ("time_updated", Sql::Integer(now)),
                ],
                false,
            );
            return Ok(());
        }
        self.run_action(row, now, None, false).await
    }
}

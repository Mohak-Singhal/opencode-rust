//! Running an automation's action: prompt and subagent targets, shell and code actions, admission, and completion.

use oc_schema::types::SessionInfo;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

mod actions;

use super::{
    AutomationError, Automations, DISABLED_RETRY, Invocation, LATE_AFTER, Values, code, event,
    matches_author, opt, run_session_id, text,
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

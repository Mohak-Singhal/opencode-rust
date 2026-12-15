//! Subagent eligibility, model resolution, and child-session creation
//! (split from `subagent` for size; a second `impl CoreHost` block in a
//! child module).

use oc_schema::types::ModelRef;
use oc_tools::host::*;
use serde_json::Value;

use super::CoreHost;
use super::helpers::apply_effort_variant;

impl CoreHost {
    /// The agent `agent_id`, if it may run as a subagent of `parent` at this depth.
    pub(super) fn subagent_allowed(
        &self,
        request: &CodeModeAgentRequest,
        parent: &oc_schema::types::SessionInfo,
        agent_id: &str,
    ) -> Result<crate::agent::Agent, String> {
        let agent = self
            .app
            .agents
            .read()
            .items
            .get(agent_id)
            .cloned()
            .ok_or_else(|| format!("Unknown agent: {agent_id}"))?;
        if !matches!(
            agent.mode,
            crate::agent::Mode::Subagent | crate::agent::Mode::All
        ) {
            return Err(format!("Agent {agent_id} cannot run as a subagent"));
        }
        let mut depth = 0usize;
        let mut cursor = parent.parent_id.clone();
        while let Some(id) = cursor {
            depth += 1;
            cursor = self.app.sessions.get(&id).ok().and_then(|s| s.parent_id);
        }
        if request.max_depth.is_some_and(|limit| depth >= limit) {
            return Err(format!(
                "agent() cannot start agents this deep (limit {}).",
                request.max_depth.expect("is_some_and above")
            ));
        }
        Ok(agent)
    }

    /// The subagent's model: the request's, else the agent's, else the parent's, with the effort variant applied.
    pub(super) async fn subagent_model(
        &self,
        request: &CodeModeAgentRequest,
        parent: &oc_schema::types::SessionInfo,
        agent: &crate::agent::Agent,
    ) -> Result<Option<ModelRef>, String> {
        let mut model = if let Some(specifier) = request.model.as_deref() {
            let (spec, hash_variant) = specifier
                .split_once('#')
                .map_or((specifier, None), |(m, v)| (m, Some(v)));
            let (provider_id, model_id) = spec.split_once('/').ok_or_else(|| format!("Invalid model \"{specifier}\". Use \"providerID/modelID\" or \"providerID/modelID#variant\"."))?;
            Some(ModelRef {
                id: model_id.into(),
                provider_id: provider_id.into(),
                variant: hash_variant.map(str::to_string),
            })
        } else {
            agent.model.clone().or(parent.model.clone())
        };
        if let (Some(model_ref), Some(engine)) = (
            model.as_mut(),
            self.engine.as_ref().and_then(std::sync::Weak::upgrade),
        ) {
            let location = engine
                .location(&parent.location.directory)
                .await
                .map_err(|e| e.to_string())?;
            let catalog = engine
                .models
                .catalog_at(&location.entries, self.location.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            if let Some(info) = catalog.model(&model_ref.provider_id, &model_ref.id) {
                model_ref.variant = apply_effort_variant(
                    &info.variants,
                    model_ref.variant.as_deref(),
                    request.effort.as_deref(),
                    false,
                );
            }
        }
        Ok(model)
    }

    /// Creates the child session the subagent runs in, marked as an `agent()` session.
    pub(super) async fn create_child_session(
        &self,
        request: &CodeModeAgentRequest,
        parent: &oc_schema::types::SessionInfo,
        agent_id: &str,
        model: Option<ModelRef>,
        worker: bool,
    ) -> Result<oc_schema::types::SessionInfo, String> {
        let title = request.label.clone().unwrap_or_else(|| {
            if worker {
                agent_id.to_string()
            } else {
                request.prompt.chars().take(80).collect()
            }
        });
        let child_id = oc_schema::id::session();
        let mut metadata = parent.metadata.clone().unwrap_or_default();
        let mut marker = crate::codemode::agents::marker(&child_id, request.schema.as_ref());
        if worker {
            marker["kind"] = Value::String("worker".into());
        }
        metadata.insert(crate::codemode::agents::METADATA_KEY.into(), marker);
        let mut permissions = parent.permissions.clone().unwrap_or_default();
        if request.schema.is_some() || worker {
            permissions.push(oc_schema::types::PermissionRule {
                action: crate::codemode::agents::OUTPUT_TOOL.into(),
                resource: "*".into(),
                effect: oc_schema::types::Effect::Allow,
            });
        }
        self.app
            .sessions
            .create(crate::session::CreateInput {
                id: Some(child_id),
                parent_id: Some(parent.id.clone()),
                title: Some(title),
                agent: Some(agent_id.into()),
                model,
                metadata: Some(metadata),
                permissions: Some(permissions),
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())
    }

    /// The child ended without calling the output tool: ask once more, then read its structured result.
    pub(super) async fn remind_for_structured_result(
        &self,
        coordinator: &crate::coordinator::Coordinator,
        child_id: &str,
        schema: &Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        let reminder = format!(
            "You ended without calling {}. Call it now with your final result, and do nothing else.",
            crate::codemode::agents::OUTPUT_TOOL
        );
        self.app
            .sessions
            .prompt(
                child_id,
                crate::session::PromptInput {
                    text: reminder,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        coordinator.wake(child_id, crate::inbox::Scope::Input);
        wait_child_idle(coordinator, child_id, cancel).await?;
        let messages = self
            .app
            .db
            .session_messages(child_id)
            .map_err(|e| e.to_string())?;
        if let Some(output) = crate::codemode::agents::structured_result(&messages, schema) {
            return Ok(output);
        }
        Err(format!(
            "The agent finished without returning a result matching the schema (session {child_id})."
        ))
    }
}

/// Waits for the child session to go idle; a cancel interrupts it and fails the `agent()` call.
pub(super) async fn wait_child_idle(
    coordinator: &crate::coordinator::Coordinator,
    child_id: &str,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<(), String> {
    tokio::select! {
        _ = coordinator.await_idle(child_id) => {},
        _ = cancel.cancelled() => {
            let _ = coordinator.interrupt(child_id, Some(crate::coordinator::Reason::User), true).await;
            return Err("agent() was interrupted".into());
        }
    }
    Ok(())
}

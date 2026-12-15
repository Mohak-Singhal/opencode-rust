//! Subagent and LLM calls made from Code Mode: agent selection, model resolution, child sessions.

use super::CoreHost;
use oc_schema::types::ModelRef;
use oc_tools::host::*;
use serde_json::Value;

mod helpers;

use helpers::{apply_effort_variant, last_answer, structured_prompt, worker_frame};
impl CoreHost {
    /// The agent `agent_id`, if it may run as a subagent of `parent` at this depth.
    fn subagent_allowed(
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
    async fn subagent_model(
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
    async fn create_child_session(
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
    async fn remind_for_structured_result(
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
async fn wait_child_idle(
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

/// Rounds a resumed agent()/worker wait allows its child to consume its own script notices before giving up
/// (upstream codemode-agents.ts `BACKGROUND_ROUNDS`).
const BACKGROUND_ROUNDS: usize = 100;
/// How long to wait for a settled script to admit its notice before checking the child again
/// (upstream `BACKGROUND_POLL`).
const BACKGROUND_POLL: std::time::Duration = std::time::Duration::from_millis(10);

impl CoreHost {
    /// The child's own backgrounded Code Mode scripts: `(job id, still running)` pairs
    /// (upstream `childScripts` over `pendingBackground`).
    fn child_codemode_scripts(&self, child_id: &str) -> Vec<(String, bool)> {
        self.app
            .jobs
            .pending_background()
            .into_iter()
            .filter_map(|item| {
                let recovery = item.get("recovery")?;
                if recovery.get("kind")?.as_str()? != "codemode"
                    || recovery.get("sessionID")?.as_str()? != child_id
                {
                    return None;
                }
                Some((
                    item.get("id")?.as_str()?.to_string(),
                    item.get("status")?.as_str() == Some("running"),
                ))
            })
            .collect()
    }

    fn child_has_synthetic_notice(&self, child_id: &str) -> bool {
        crate::inbox::list(&self.app.bus, child_id)
            .is_ok_and(|rows| rows.iter().any(|row| row.kind == "synthetic"))
    }

    /// A resumed child can end its turn while its own resumed script is still running. The script's
    /// notice is a later turn that wakes the child, so wait for it and resume the child again before
    /// reading its reply (upstream `awaitScripts`, #68385).
    async fn await_child_scripts(
        &self,
        child_id: &str,
        coordinator: &crate::coordinator::Coordinator,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), String> {
        for _round in 0..BACKGROUND_ROUNDS {
            if cancel.is_cancelled() {
                let _ = coordinator
                    .interrupt(child_id, Some(crate::coordinator::Reason::User), true)
                    .await;
                return Err("agent() was interrupted".into());
            }
            let scripts = self.child_codemode_scripts(child_id);
            let running: Vec<&str> = scripts
                .iter()
                .filter(|(_, running)| *running)
                .map(|(id, _)| id.as_str())
                .collect();
            if !running.is_empty() {
                for id in running {
                    tokio::select! {
                        _ = self.app.jobs.wait(id) => {}
                        _ = cancel.cancelled() => {
                            let _ = coordinator
                                .interrupt(child_id, Some(crate::coordinator::Reason::User), true)
                                .await;
                            return Err("agent() was interrupted".into());
                        }
                    }
                }
                continue;
            }
            // A settled script admits its notice before it acknowledges its outbox row.
            if !scripts.is_empty() {
                tokio::select! {
                    _ = tokio::time::sleep(BACKGROUND_POLL) => {}
                    _ = cancel.cancelled() => {
                        let _ = coordinator
                            .interrupt(child_id, Some(crate::coordinator::Reason::User), true)
                            .await;
                        return Err("agent() was interrupted".into());
                    }
                }
                continue;
            }
            if self.child_has_synthetic_notice(child_id) {
                coordinator.wake(child_id, crate::inbox::Scope::Input);
                // Let the resumed turn run (and promote the notice) before re-checking, instead
                // of spinning through the remaining rounds without yielding to it.
                wait_child_idle(coordinator, child_id, cancel).await?;
                continue;
            }
            // The notice's wake may already have started the child's next turn, which promotes the
            // notice and leaves neither row while it still runs. Wait for that turn before reading
            // the reply.
            wait_child_idle(coordinator, child_id, cancel).await?;
            let settled = self.child_codemode_scripts(child_id);
            if settled.is_empty() && !self.child_has_synthetic_notice(child_id) {
                return Ok(());
            }
        }
        Ok(())
    }
}

impl CoreHost {
    pub(super) async fn code_mode_agent(
        &self,
        request: CodeModeAgentRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        let parent = self
            .app
            .sessions
            .get(&request.session_id)
            .map_err(|e| e.to_string())?;
        let agent_id = request.agent.clone().unwrap_or_else(|| "general".into());
        let agent = self.subagent_allowed(&request, &parent, &agent_id)?;
        self.ask_permission(PermissionRequest {
            session_id: parent.id.clone(),
            agent: parent.agent.clone(),
            action: "subagent".into(),
            resources: vec![agent_id.to_string()],
            save: Some(vec![agent_id.to_string()]),
            metadata: None,
            source: PermissionSource {
                message_id: request.message_id.clone(),
                call_id: request.call_id.clone(),
            },
        })
        .await
        .map_err(|e| format!("Subagent permission denied: {e:?}"))?;

        let model = self.subagent_model(&request, &parent, &agent).await?;
        let child = self
            .create_child_session(&request, &parent, &agent_id, model, false)
            .await?;
        let prompt = structured_prompt(&request.prompt, request.schema.as_ref());
        self.app
            .sessions
            .prompt(
                &child.id,
                crate::session::PromptInput {
                    text: prompt,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        let Some(coordinator) = self.app.coordinator.get() else {
            return Err("Subagent coordinator is unavailable".into());
        };
        coordinator.wake(&child.id, crate::inbox::Scope::Input);
        wait_child_idle(coordinator, &child.id, &cancel).await?;
        self.await_child_scripts(&child.id, coordinator, &cancel)
            .await?;
        let messages = self
            .app
            .db
            .session_messages(&child.id)
            .map_err(|e| e.to_string())?;
        if let Some(schema) = request.schema.as_ref()
            && let Some(output) = crate::codemode::agents::structured_result(&messages, schema)
        {
            return Ok(output);
        }
        if let Some(ref schema) = request.schema {
            return self
                .remind_for_structured_result(coordinator, &child.id, schema, &cancel)
                .await;
        }
        Ok(Value::String(last_answer(messages)?))
    }

    pub(super) async fn code_mode_worker_start(
        &self,
        request: CodeModeWorkerStartRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        let parent = self
            .app
            .sessions
            .get(&request.session_id)
            .map_err(|e| e.to_string())?;
        let agent_id = request.agent.as_deref().unwrap_or("general");
        let agent_id = agent_id.to_string();
        let agent_request = CodeModeAgentRequest {
            session_id: request.session_id.clone(),
            message_id: request.message_id.clone(),
            call_id: request.call_id.clone(),
            prompt: String::new(),
            agent: request.agent,
            model: request.model,
            effort: None,
            system: None,
            label: request.label,
            schema: None,
            max_depth: request.max_depth,
        };
        let agent = self.subagent_allowed(&agent_request, &parent, &agent_id)?;
        self.ask_permission(PermissionRequest {
            session_id: parent.id.clone(),
            agent: parent.agent.clone(),
            action: "subagent".into(),
            resources: vec![agent_id.clone()],
            save: Some(vec![agent_id.clone()]),
            metadata: None,
            source: PermissionSource {
                message_id: request.message_id,
                call_id: request.call_id,
            },
        })
        .await
        .map_err(|e| format!("Subagent permission denied: {e:?}"))?;
        if cancel.is_cancelled() {
            return Err("The Code Mode execution was interrupted.".into());
        }
        let model = self.subagent_model(&agent_request, &parent, &agent).await?;
        let child = self
            .create_child_session(&agent_request, &parent, &agent_id, model, true)
            .await?;
        crate::codemode::agents::open_worker(&child.id);
        Ok(child.id)
    }

    pub(super) async fn code_mode_worker_ask(
        &self,
        request: CodeModeWorkerAskRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        if !crate::codemode::agents::worker_is_open(&request.child_session_id) {
            return Err(format!("Worker {} is closed.", request.child_session_id));
        }
        let child = self
            .app
            .sessions
            .get(&request.child_session_id)
            .map_err(|e| e.to_string())?;
        let marker = child
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(crate::codemode::agents::METADATA_KEY))
            .ok_or_else(|| format!("Worker {} is closed.", request.child_session_id))?;
        if marker.get("kind").and_then(Value::as_str) != Some("worker")
            || marker.get("closed").and_then(Value::as_bool) == Some(true)
        {
            return Err(format!("Worker {} is closed.", request.child_session_id));
        }
        let mut marker = marker.clone();
        if let Some(schema) = request.schema.as_ref() {
            let (schema, wrapped) = crate::codemode::agents::output_schema(schema);
            marker["structured"] = Value::Bool(true);
            marker["schema"] = schema;
            marker["wrapped"] = Value::Bool(wrapped);
            let mut metadata = child.metadata.clone().unwrap_or_default();
            metadata.insert(crate::codemode::agents::METADATA_KEY.into(), marker.clone());
            self.app
                .sessions
                .set_metadata(&child.id, metadata)
                .map_err(|e| e.to_string())?;
        }
        let before = self
            .app
            .db
            .session_messages(&child.id)
            .map_err(|e| e.to_string())?;
        let before_seq = before
            .iter()
            .map(|(sequence, _)| *sequence)
            .max()
            .unwrap_or(0);
        let first_turn = !before
            .iter()
            .any(|(_, message)| matches!(message, oc_schema::Message::User { .. }));
        let text = if first_turn {
            worker_frame(&request.prompt, request.schema.is_some())
        } else if request.schema.is_some() {
            format!(
                "{}\n\nWhen done, call `{}` once with your result. Do not put the result in a text reply.",
                request.prompt,
                crate::codemode::agents::OUTPUT_TOOL
            )
        } else {
            request.prompt.clone()
        };
        self.app
            .sessions
            .prompt(
                &child.id,
                crate::session::PromptInput {
                    text,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        let coordinator = self
            .app
            .coordinator
            .get()
            .ok_or_else(|| "Subagent coordinator is unavailable".to_string())?;
        coordinator.wake(&child.id, crate::inbox::Scope::Input);
        wait_child_idle(coordinator, &child.id, &cancel).await?;
        self.await_child_scripts(&child.id, coordinator, &cancel)
            .await?;
        let messages = self
            .app
            .db
            .session_messages(&child.id)
            .map_err(|e| e.to_string())?;
        let new_messages: Vec<_> = messages
            .into_iter()
            .filter(|(sequence, _)| *sequence > before_seq)
            .collect();
        let result = if let Some(schema) = request.schema.as_ref() {
            if let Some(output) = crate::codemode::agents::structured_result(&new_messages, schema)
            {
                Ok(output)
            } else {
                // Surface a failed assistant turn instead of retrying it as a schema miss.
                let _ = last_answer(new_messages.clone())?;
                self.app
                    .sessions
                    .prompt(
                        &child.id,
                        crate::session::PromptInput {
                            text: format!(
                                "You ended without calling {}. Call it now with your result, and do nothing else.",
                                crate::codemode::agents::OUTPUT_TOOL
                            ),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                coordinator.wake(&child.id, crate::inbox::Scope::Input);
                wait_child_idle(coordinator, &child.id, &cancel).await?;
                self.await_child_scripts(&child.id, coordinator, &cancel)
                    .await?;
                let messages = self
                    .app
                    .db
                    .session_messages(&child.id)
                    .map_err(|e| e.to_string())?;
                let new_messages: Vec<_> = messages
                    .into_iter()
                    .filter(|(sequence, _)| *sequence > before_seq)
                    .collect();
                crate::codemode::agents::structured_result(&new_messages, schema).ok_or_else(|| {
                    format!(
                        "Worker {} did not return a value matching the requested schema.",
                        child.id
                    )
                })
            }
        } else {
            last_answer(new_messages).map(Value::String)
        };
        if request.schema.is_some() {
            let current = self
                .app
                .sessions
                .get(&child.id)
                .map_err(|e| e.to_string())?;
            let mut metadata = current.metadata.unwrap_or_default();
            let closing = metadata
                .get(crate::codemode::agents::METADATA_KEY)
                .and_then(|marker| marker.get("closed"))
                .and_then(Value::as_bool)
                == Some(true);
            if !closing {
                metadata.insert(
                    crate::codemode::agents::METADATA_KEY.into(),
                    serde_json::json!({"childID": child.id, "kind": "worker", "structured": false}),
                );
                self.app
                    .sessions
                    .set_metadata(&child.id, metadata)
                    .map_err(|e| e.to_string())?;
            }
        }
        result
    }

    pub(super) async fn code_mode_worker_jobs(
        &self,
        child_session_id: &str,
    ) -> Result<Vec<CodeModeWorkerJob>, String> {
        Ok(self.app.jobs.code_mode_worker_jobs(child_session_id))
    }

    pub(super) async fn code_mode_worker_stop(&self, child_session_id: &str) -> Result<(), String> {
        self.stop_worker_tree(child_session_id).await
    }

    pub(super) async fn code_mode_worker_close(
        &self,
        child_session_id: &str,
    ) -> Result<(), String> {
        crate::codemode::agents::close_worker(child_session_id);
        if let Ok(child) = self.app.sessions.get(child_session_id) {
            let mut metadata = child.metadata.clone().unwrap_or_default();
            let mut marker = metadata
                .get(crate::codemode::agents::METADATA_KEY)
                .cloned()
                .unwrap_or(Value::Object(Default::default()));
            marker["closed"] = Value::Bool(true);
            metadata.insert(crate::codemode::agents::METADATA_KEY.into(), marker);
            self.app
                .sessions
                .set_metadata(child_session_id, metadata)
                .map_err(|e| e.to_string())?;
        }
        self.stop_worker_tree(child_session_id).await
    }

    async fn stop_worker_tree(&self, root: &str) -> Result<(), String> {
        let mut pending = vec![root.to_string()];
        let mut seen = std::collections::HashSet::new();
        while let Some(session) = pending.pop() {
            if !seen.insert(session.clone()) {
                continue;
            }
            pending.extend(self.session_children(&session, 10_000).await?);
            self.app.jobs.cancel_session(&session);
            if let Some(coordinator) = self.app.coordinator.get() {
                coordinator
                    .interrupt(&session, Some(crate::coordinator::Reason::User), false)
                    .await;
                coordinator.await_idle(&session).await;
            }
        }
        Ok(())
    }

    pub(super) async fn code_mode_llm(
        &self,
        request: CodeModeAgentRequest,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        let parent = self
            .app
            .sessions
            .get(&request.session_id)
            .map_err(|e| e.to_string())?;
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| "Model generation is unavailable in this environment".to_string())?;
        let location = engine
            .location(&parent.location.directory)
            .await
            .map_err(|e| e.to_string())?;
        let catalog = engine
            .models
            .catalog_at(&location.entries, self.location.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        let mut model_ref = if let Some(specifier) = request.model.as_deref() {
            let (spec, variant) = specifier
                .split_once('#')
                .map_or((specifier, None), |(m, v)| (m, Some(v.to_string())));
            let (provider, model) = spec.split_once('/').ok_or_else(|| format!("Invalid model \"{specifier}\". Use \"providerID/modelID\" or \"providerID/modelID#variant\"."))?;
            ModelRef {
                provider_id: provider.into(),
                id: model.into(),
                variant,
            }
        } else {
            parent
                .model
                .clone()
                .ok_or_else(|| "No model is selected for this session".to_string())?
        };
        if let Some(info) = catalog.model(&model_ref.provider_id, &model_ref.id) {
            model_ref.variant = apply_effort_variant(
                &info.variants,
                model_ref.variant.as_deref(),
                request.effort.as_deref(),
                true,
            );
        }
        let resolved = engine
            .models
            .resolve_selected(
                self.location.as_deref(),
                &catalog,
                &parent.id,
                &model_ref,
                crate::plugin_request::Kind::Generate,
                parent.agent.as_deref().unwrap_or("build"),
            )
            .await
            .map_err(|e| e.to_string())?;
        let model_ref = resolved.model_ref();
        let prompt = structured_prompt(&request.prompt, request.schema.as_ref());
        let mut llm_request = oc_ai::LLMRequest::new(resolved.language_model);
        if let Some(system) = request.system.as_deref() {
            llm_request = llm_request.system(system);
        }
        llm_request = llm_request.prompt(prompt);
        let shaped = crate::plugin_request::shape(
            &engine.app.plugins,
            self.location.as_deref().unwrap_or(&location.key),
            crate::plugin_request::Kind::Generate,
            &parent.id,
            parent.agent.as_deref().unwrap_or("build"),
            &model_ref,
            &mut llm_request,
            None,
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Some(result) = shaped.result {
            return Ok(Value::String(result));
        }
        let response = tokio::select! {
            result = engine.client.generate_with(llm_request, cancel.clone(), shaped.http) => result.map_err(|e| e.to_string())?,
            _ = cancel.cancelled() => return Err("llm() was interrupted".into()),
        };
        Ok(Value::String(response.text()))
    }
}

#[cfg(test)]
mod tests;

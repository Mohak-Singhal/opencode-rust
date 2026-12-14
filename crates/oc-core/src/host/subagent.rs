//! Subagent and LLM calls made from Code Mode: agent selection, model resolution, child sessions.

use super::CoreHost;
use oc_schema::types::ModelRef;
use oc_tools::host::*;
use serde_json::Value;

fn structured_prompt(prompt: &str, schema: Option<&Value>) -> String {
    if schema.is_some() {
        format!(
            "{prompt}\n\nWhen you are done, call `{}` exactly once with your final result. Do not answer in prose.",
            crate::codemode::agents::OUTPUT_TOOL
        )
    } else {
        prompt.to_string()
    }
}

fn apply_effort_variant(
    variants: &[oc_ai::catalog::types::Variant],
    selected: Option<&str>,
    effort: Option<&str>,
    default_low: bool,
) -> Option<String> {
    if effort.is_none() && !default_low {
        return selected.map(str::to_string);
    }
    if variants.is_empty() {
        return selected.map(str::to_string);
    }
    const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
    let index = effort.and_then(|e| EFFORTS.iter().position(|item| *item == e));
    let preferred: Vec<&str> = if let Some(index) = index {
        EFFORTS[..=index]
            .iter()
            .rev()
            .copied()
            .chain(EFFORTS[index + 1..].iter().copied())
            .collect()
    } else {
        vec!["low", "minimal", "none"]
    };
    preferred
        .into_iter()
        .find(|candidate| variants.iter().any(|variant| variant.id == *candidate))
        .map(str::to_string)
        .or_else(|| selected.map(str::to_string))
}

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
    ) -> Result<oc_schema::types::SessionInfo, String> {
        let title = request
            .label
            .clone()
            .unwrap_or_else(|| request.prompt.chars().take(80).collect());
        let child_id = oc_schema::id::session();
        let mut metadata = parent.metadata.clone().unwrap_or_default();
        metadata.insert(
            crate::codemode::agents::METADATA_KEY.into(),
            crate::codemode::agents::marker(&child_id, request.schema.as_ref()),
        );
        let mut permissions = parent.permissions.clone().unwrap_or_default();
        if request.schema.is_some() {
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

/// The text of the last completed assistant message, or its error.
fn last_answer(messages: Vec<(i64, oc_schema::Message)>) -> Result<String, String> {
    messages
        .into_iter()
        .rev()
        .find_map(|(_, message)| match message {
            oc_schema::Message::Assistant(assistant) if assistant.time.completed.is_some() => {
                if let Some(error) = assistant.error {
                    Some(Err(format!("{}: {}", error.kind, error.message)))
                } else {
                    let text = assistant
                        .content
                        .iter()
                        .filter_map(|part| match part {
                            oc_schema::message::AssistantContent::Text { text, .. } => {
                                Some(text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    Some(Ok(text))
                }
            }
            _ => None,
        })
        .ok_or_else(|| "The agent finished without a text response.".to_string())?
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
        let agent_id = request.agent.as_deref().unwrap_or("general");
        let agent = self.subagent_allowed(&request, &parent, agent_id)?;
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
            .create_child_session(&request, &parent, agent_id, model)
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

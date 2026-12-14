//! `ToolHost` implementation: how tools call back into core.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use oc_schema::types::ModelRef;
use oc_tools::host::*;

use crate::app::App;
use crate::permission::{AssertInput, PermissionError as CoreError, Source};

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

pub struct CoreHost {
    pub app: Arc<App>,
    /// Skills visible to this session's location.
    pub skills: Arc<Vec<SkillInfo>>,
    /// MCP skill manifests for this selected request, populated without reading file bodies.
    pub mcp_skill_entries:
        Arc<parking_lot::RwLock<std::collections::HashMap<String, oc_mcp::skills::McpSkill>>>,
    /// MCP manager of the session's location.
    pub mcp: Option<Arc<oc_mcp::manager::McpManager>>,
    /// Plugin location key of the session (`shell.create.before`).
    pub location: Option<String>,
    /// The engine, for generation calls tools make at the session's location (`Generate.image`).
    pub engine: Option<std::sync::Weak<crate::runner::Engine>>,
    /// The background Code Mode job the tools run inside (`Job.BlockingParent`): their own waits don't hold the
    /// session.
    pub blocking_parent: Option<String>,
    /// Location-level opt-in for `fetch("opencode:///api/...")`.
    pub opencode_api_enabled: bool,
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
                request.max_depth.unwrap()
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

#[async_trait]
impl ToolHost for CoreHost {
    fn code_mode_api_enabled(&self) -> bool {
        self.opencode_api_enabled
    }

    /// `Npm.which(pkg)`: the package's current generation in the npm cache, then its `node_modules/.bin` entry.
    /// A package the cache has not installed resolves to `None`; this host does not install one on demand.
    async fn npm_which(&self, package: &str) -> Option<String> {
        let root = self
            .app
            .global
            .cache
            .join("npm")
            .join(oc_plugin::npm::cache_key(package));
        let generation = oc_plugin::npm::Npm::current(&root)?;
        oc_tools::util::npm_bin(&generation, package, None)
            .map(|p| p.to_string_lossy().into_owned())
    }

    async fn code_mode_api(
        &self,
        request: CodeModeApiRequest,
    ) -> Result<CodeModeApiResponse, String> {
        let api = self
            .app
            .code_mode_api()
            .ok_or_else(|| "opencode:// URLs are unavailable in this environment.".to_string())?;
        api(request).await
    }

    fn websearch(&self) -> Option<Arc<oc_tools::websearch::WebSearch>> {
        self.app.plugins.websearch_for(self.location.as_deref()?)
    }

    async fn check_permission(&self, r: PermissionRequest) -> Result<(), PermissionError> {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app
            .permissions
            .assert_not_denied(input)
            .await
            .map_err(|e| match e {
                CoreError::Declined => PermissionError::Declined,
                CoreError::Corrected { feedback } => PermissionError::Corrected { feedback },
                blocked @ CoreError::Blocked { .. } => PermissionError::Blocked {
                    message: blocked.to_string(),
                },
            })
    }

    async fn permission_rules(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Vec<oc_schema::types::PermissionRule> {
        self.app
            .permissions
            .configured_rules(session_id, Some(agent))
    }

    async fn permission_allows(&self, r: PermissionRequest) -> bool {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app.permissions.allows(input).await
    }

    async fn ask_permission(&self, r: PermissionRequest) -> Result<(), PermissionError> {
        let input = AssertInput {
            id: None,
            session_id: r.session_id,
            action: r.action,
            resources: r.resources,
            save: r.save,
            metadata: r.metadata,
            source: Some(Source {
                kind: "tool".into(),
                message_id: r.source.message_id,
                id: r.source.call_id,
            }),
            agent: r.agent,
        };
        self.app
            .permissions
            .assert(input)
            .await
            .map_err(|e| match e {
                CoreError::Declined => PermissionError::Declined,
                CoreError::Corrected { feedback } => PermissionError::Corrected { feedback },
                blocked @ CoreError::Blocked { .. } => PermissionError::Blocked {
                    message: blocked.to_string(),
                },
            })
    }

    async fn ask_form(&self, request: FormRequest) -> Result<FormResponse, String> {
        let input = serde_json::json!({
            "sessionID": request.session_id,
            "title": request.title,
            "metadata": request.metadata,
            "fields": request.fields,
        });
        match self
            .app
            .forms
            .ask(&input)
            .await
            .map_err(|e| e.to_string())?
        {
            crate::form::State::Answered(a) => Ok(FormResponse::Answered(a)),
            crate::form::State::Cancelled(message) => Ok(FormResponse::Cancelled { message }),
            crate::form::State::Pending => Ok(FormResponse::Cancelled { message: None }),
        }
    }

    async fn load_instructions(&self, session_id: &str, paths: Vec<PathBuf>) -> Result<(), String> {
        let session = self
            .app
            .sessions
            .get(session_id)
            .map_err(|e| e.to_string())?;
        // Dedupe against paths already loaded into current history.
        let loaded: Vec<String> = self
            .app
            .db
            .session_messages(session_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Synthetic {
                    metadata: Some(meta),
                    ..
                } => meta
                    .get("instruction")
                    .and_then(|i| i.get("paths"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| p.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    }),
                _ => None,
            })
            .flatten()
            .collect();
        let files: Vec<crate::instructions::File> = paths
            .into_iter()
            .map(|p| p.display().to_string())
            .filter(|p| !loaded.contains(p))
            .filter_map(|p| {
                std::fs::read_to_string(&p)
                    .ok()
                    .map(|content| crate::instructions::File { path: p, content })
            })
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let project = crate::project::get(&self.app.bus, &session.project_id)
            .ok()
            .flatten()
            .and_then(|p| {
                p.get("canonical")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| PathBuf::from(&session.location.directory));
        let (text, description, metadata) = crate::discovery::nested_synthetic(&files, &project);
        self.app
            .bus
            .commit_one(oc_schema::event::SessionEvent::Synthetic {
                session_id: session_id.into(),
                text,
                description: Some(description),
                metadata: metadata.as_object().cloned(),
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn get_skill(&self, id: &str) -> Result<Option<SkillInfo>, String> {
        if let Some(skill) = self.skills.iter().find(|s| s.id == id).cloned() {
            return Ok(Some(skill));
        }
        let Some((server, uri)) = crate::mcp::skills::address(id) else {
            return Ok(None);
        };
        let Some(mcp) = &self.mcp else {
            return Ok(None);
        };
        let remote = mcp
            .get_skill(&server, &uri)
            .await
            .map_err(|error| format!("MCP server \"{server}\" did not confirm {uri}: {error}"))?;
        let Some(remote) = remote else {
            return Ok(None);
        };
        if matches!(
            &remote.entry.resources,
            oc_mcp::skills::SkillResources::Dynamic
        ) {
            return Ok(None);
        }
        let Some(resolved_id) = crate::mcp::skills::confirmed_id(&server, &uri) else {
            return Ok(None);
        };
        let remote = self
            .mcp_skill_entries
            .read()
            .get(&resolved_id)
            .cloned()
            .unwrap_or(remote);
        let skill = skill_info(&resolved_id, &remote)?;
        self.mcp_skill_entries
            .write()
            .entry(resolved_id)
            .or_insert(remote);
        Ok(Some(skill))
    }

    async fn load_skill_content(&self, id: &str) -> Result<Option<String>, String> {
        let Some(remote) = self.mcp_skill_entries.read().get(id).cloned() else {
            return Ok(self
                .skills
                .iter()
                .find(|skill| skill.id == id)
                .map(|skill| skill.content.clone()));
        };
        let Some(mcp) = &self.mcp else {
            return Err("MCP is unavailable".into());
        };
        let result = mcp
            .read_skill(&remote.server, &remote.entry, None)
            .await
            .map_err(|error| format!("Failed to load SKILL.md of MCP skill {id}: {error}"))?;
        let body = result
            .body
            .ok_or_else(|| format!("MCP skill {id} did not return a verified SKILL.md body"))?;
        Ok(Some(format!(
            "This skill comes from MCP server \"{}\", not from this machine.\n\n{body}",
            remote.server
        )))
    }

    async fn list_skills(&self) -> Result<Vec<SkillInfo>, String> {
        Ok(self.skills.as_ref().clone())
    }

    async fn read_skill_file(&self, id: &str, file: &str) -> Result<Option<Vec<u8>>, String> {
        if file.is_empty() {
            return Ok(None);
        }
        let remote = self.mcp_skill_entries.read().get(id).cloned();
        let Some(remote) = remote else {
            return Ok(self
                .skills
                .iter()
                .find(|skill| skill.id == id)
                .and_then(|skill| {
                    if file == "SKILL.md" {
                        Some(skill.content.as_bytes().to_vec())
                    } else {
                        skill
                            .files
                            .iter()
                            .find(|(path, _)| path == file)
                            .map(|(_, text)| text.as_bytes().to_vec())
                    }
                }));
        };
        if file == "SKILL.md" {
            let Some(mcp) = &self.mcp else {
                return Err("MCP is unavailable".into());
            };
            let result = mcp
                .read_skill(&remote.server, &remote.entry, None)
                .await
                .map_err(|error| format!("Failed to load SKILL.md of MCP skill {id}: {error}"))?;
            return result
                .body
                .map(|body| Some(body.into_bytes()))
                .ok_or_else(|| format!("MCP skill {id} did not return a verified SKILL.md body"));
        }
        if remote.entry.resource(Some(file)).is_none() {
            return Ok(None);
        }
        let Some(mcp) = &self.mcp else {
            return Err("MCP is unavailable".into());
        };
        let result = mcp
            .read_skill(&remote.server, &remote.entry, Some(file))
            .await
            .map_err(|error| format!("Failed to load {file} of MCP skill {id}: {error}"))?;
        Ok(Some(result.bytes))
    }

    async fn mcp_servers(&self) -> Result<Vec<String>, String> {
        Ok(self
            .mcp
            .as_ref()
            .map(|m| m.servers().into_iter().map(|s| s.name).collect())
            .unwrap_or_default())
    }

    async fn mcp_resource_catalog(&self) -> Result<Value, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        serde_json::to_value(m.resource_catalog().await).map_err(|e| e.to_string())
    }

    async fn mcp_resources(&self, server: &str) -> Result<Value, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        let r = m.resources(server).await.map_err(|e| e.to_string())?;
        serde_json::to_value(r).map_err(|e| e.to_string())
    }

    async fn mcp_read_resource(&self, server: &str, uri: &str) -> Result<Option<Value>, String> {
        let Some(m) = &self.mcp else {
            return Err(unsupported("MCP"));
        };
        let r = m
            .read_resource(server, uri)
            .await
            .map_err(|e| e.to_string())?;
        Ok(r.map(|r| serde_json::to_value(r).unwrap_or(Value::Null)))
    }

    async fn mcp_call_tool(
        &self,
        server: &str,
        name: &str,
        args: Value,
        session_id: &str,
    ) -> Result<McpCallResult, McpCallError> {
        let Some(m) = &self.mcp else {
            return Err(McpCallError::Other(unsupported("MCP")));
        };
        match m
            .call_tool(server, name, Some(args), Some(session_id))
            .await
        {
            Ok(r) => Ok(McpCallResult {
                content: r
                    .content
                    .into_iter()
                    .map(|c| match c {
                        oc_mcp::types::CallToolContent::Text { text } => McpContent::Text(text),
                        oc_mcp::types::CallToolContent::Media {
                            data,
                            mime_type,
                            uri,
                        } => McpContent::Data {
                            data,
                            mime: mime_type,
                            uri,
                        },
                    })
                    .collect(),
                structured: r.structured,
                is_error: r.is_error,
            }),
            Err(oc_mcp::manager::ManagerError::NotFound(s)) => {
                Err(McpCallError::NotFound { server: s })
            }
            Err(oc_mcp::manager::ManagerError::ToolCall { message, .. }) => {
                Err(McpCallError::ToolCall { message })
            }
            Err(e) => Err(McpCallError::Other(e.to_string())),
        }
    }

    async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
        let s = self
            .app
            .sessions
            .get(session_id)
            .map_err(|e| e.to_string())?;
        Ok(SessionSummary {
            id: s.id,
            parent_id: s.parent_id,
            agent: s.agent,
            model: s.model,
            directory: s.location.directory,
        })
    }

    async fn session_create(
        &self,
        parent_id: &str,
        title: &str,
        agent: &str,
        model: Option<ModelRef>,
    ) -> Result<SessionSummary, String> {
        let s = self
            .app
            .sessions
            .create(crate::session::CreateInput {
                parent_id: Some(parent_id.into()),
                title: Some(title.into()),
                agent: Some(agent.into()),
                model,
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(SessionSummary {
            id: s.id,
            parent_id: s.parent_id,
            agent: s.agent,
            model: s.model,
            directory: s.location.directory,
        })
    }

    async fn session_switch_agent(&self, session_id: &str, agent: &str) -> Result<(), String> {
        self.app
            .sessions
            .switch_agent(session_id, agent)
            .map_err(|e| e.to_string())
    }

    async fn session_switch_model(&self, session_id: &str, model: ModelRef) -> Result<(), String> {
        self.app
            .sessions
            .switch_model(session_id, model)
            .map_err(|e| e.to_string())
    }

    async fn session_prompt(
        &self,
        session_id: &str,
        text: &str,
        resume: Option<bool>,
    ) -> Result<(), String> {
        self.app
            .sessions
            .prompt(
                session_id,
                crate::session::PromptInput {
                    text: text.into(),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        if resume != Some(false)
            && let Some(c) = self.app.coordinator.get()
        {
            c.wake(session_id, crate::inbox::Scope::Input);
        }
        Ok(())
    }

    async fn code_mode_agent(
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

    async fn code_mode_llm(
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

    async fn session_search(&self, input: Value, project_id: &str) -> Result<Value, String> {
        crate::session::search::search(&self.app.db, &input, project_id)
    }

    async fn session_read(&self, input: Value) -> Result<Value, String> {
        crate::session::search::read(&self.app.db, &input)
    }

    async fn session_children(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<String>, String> {
        self.app.db.with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE parent_id = ? ORDER BY time_updated DESC, id DESC LIMIT ?")?;
            s.query_map(rusqlite::params![session_id, limit as i64], |r| r.get::<_, String>(0))?.collect()
        }).map_err(|e| e.to_string())
    }

    async fn session_cancel_jobs(&self, session_id: &str) -> Result<(), String> {
        self.app.jobs.cancel_session(session_id);
        Ok(())
    }

    async fn session_interrupt(&self, session_id: &str) -> Result<(), String> {
        if let Some(c) = self.app.coordinator.get() {
            c.interrupt(session_id, Some(crate::coordinator::Reason::User), false)
                .await;
        }
        Ok(())
    }

    async fn session_rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.app
            .sessions
            .rename(session_id, title)
            .map_err(|e| e.to_string())
    }

    async fn session_move(&self, session_id: &str, directory: &str) -> Result<(), String> {
        let Some(mover) = self.app.session_mover.get() else {
            return Err("Session moves are not available".into());
        };
        mover(session_id.to_string(), directory.to_string()).await
    }

    async fn session_synthetic(&self, m: SyntheticMessage) -> Result<(), String> {
        let admit = self.app.sessions.synthetic(
            &m.session_id,
            m.id,
            m.text,
            Some(m.description),
            Some(m.metadata),
            None,
        );
        let admitted = if m.unlocated {
            crate::bus::without_location_async(admit).await
        } else {
            admit.await
        };
        admitted.map_err(|e| e.to_string())?;
        if let Some(c) = self.app.coordinator.get() {
            c.wake(&m.session_id, crate::inbox::Scope::Input);
        }
        Ok(())
    }

    async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        let metadata_session = start
            .metadata
            .get("sessionID")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Ok(self.app.jobs.start_with(
            start.id,
            start.kind,
            start.title,
            metadata_session,
            start.recovery,
            start.run,
        ))
    }

    async fn job_block(
        &self,
        id: &str,
        session_id: &str,
    ) -> Result<Option<JobBlockResult>, String> {
        Ok(self
            .app
            .jobs
            .block_under(id, session_id, self.blocking_parent.as_deref())
            .await)
    }

    async fn job_background(&self, id: &str) -> Result<Option<JobInfo>, String> {
        Ok(self.app.jobs.background(id))
    }

    async fn job_wait(&self, id: &str) -> Result<Option<JobInfo>, String> {
        Ok(self.app.jobs.wait(id).await)
    }

    async fn job_cancel(&self, id: &str) -> Result<(), String> {
        self.app.jobs.cancel(id);
        Ok(())
    }

    async fn job_complete_background(&self, notification_id: &str) -> Result<(), String> {
        self.app.jobs.complete_background(notification_id);
        Ok(())
    }

    async fn subagent_job_start(&self, recovery: JobRecovery) -> Result<(), String> {
        if !matches!(recovery, JobRecovery::Subagent { .. }) {
            return Err("not a subagent".into());
        }
        crate::job::start_subagent(&self.app, recovery, None);
        Ok(())
    }

    async fn subagent_running(&self, session_id: &str) -> bool {
        self.app
            .coordinator
            .get()
            .is_some_and(|c| c.is_active(session_id))
            || self
                .app
                .jobs
                .get(session_id)
                .is_some_and(|j| j.status == JobStatus::Running)
    }

    async fn session_environment(
        &self,
        session_id: &str,
    ) -> Option<std::collections::HashMap<String, String>> {
        self.app.environments.lock().get(session_id).cloned()
    }

    async fn shell_create_before(&self, invocation: &mut ShellInvocation) -> Result<(), String> {
        match &self.location {
            Some(key) => self.app.plugins.shell_before(key, invocation).await,
            None => Ok(()),
        }
    }

    async fn worktree_create(&self, project_id: &str, name: &str) -> Result<Value, String> {
        let strategies =
            crate::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await;
        let dir = crate::worktree::create(
            &self.app.bus,
            &self.app.global,
            project_id,
            None,
            None,
            None,
            Some(name),
            None,
            &strategies,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({"directory": dir.display().to_string()}))
    }

    async fn worktree_list(&self, project_id: &str) -> Result<Value, String> {
        crate::worktree::list(&self.app.bus, project_id)
            .map(Value::Array)
            .map_err(|e| e.to_string())
    }

    async fn worktree_remove(
        &self,
        project_id: &str,
        directory: &str,
        force: bool,
    ) -> Result<(), WorktreeRemoveError> {
        let strategies =
            crate::worktree::strategies(&self.app.plugins, &self.app.bus, project_id).await;
        crate::worktree::remove(&self.app.bus, project_id, directory, force, &strategies)
            .await
            .map_err(|e| match e {
                crate::worktree::WorktreeError::InvalidDirectory(_) => {
                    WorktreeRemoveError::InvalidDirectory
                }
                crate::worktree::WorktreeError::Git {
                    force_required: Some(true),
                    ..
                } => WorktreeRemoveError::ForceRequired,
                other => WorktreeRemoveError::Other(other.to_string()),
            })
    }

    async fn models_available(&self) -> Result<Vec<ModelSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("models are unavailable")?;
        Ok(catalog
            .available_models()
            .into_iter()
            .map(model_summary)
            .collect())
    }

    async fn models_list(&self, types: &[String]) -> Result<Vec<ModelSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("models are unavailable")?;
        Ok(catalog
            .available_models_of(types)
            .into_iter()
            .map(model_summary)
            .collect())
    }

    async fn generate_image(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("image generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("image generation is unavailable")?;
        engine
            .generate_image(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    async fn generate_decisions(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("decision generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("decision generation is unavailable")?;
        engine
            .generate_decisions(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    async fn generate_video_start(&self, request: Value) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("video generation is unavailable")?;
        let key = self
            .location
            .clone()
            .ok_or("video generation is unavailable")?;
        engine
            .generate_video_start(&key, &request)
            .await
            .map_err(|e| e.to_string())
    }

    async fn generate_video_wait(&self, id: &str) -> Result<Value, String> {
        let engine = self
            .engine
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or("video generation is unavailable")?;
        engine
            .generate_video_wait(id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn generate_video_cancel(&self, id: &str) -> Result<(), String> {
        let Some(engine) = self.engine.as_ref().and_then(std::sync::Weak::upgrade) else {
            return Ok(());
        };
        let _ = engine.generate_video_cancel(id).await;
        Ok(())
    }

    async fn providers_list(&self) -> Result<Vec<ProviderSummary>, String> {
        let catalog = self
            .location
            .as_deref()
            .and_then(|key| self.app.plugins.catalog(key))
            .ok_or("providers are unavailable")?;
        Ok(catalog
            .available_providers()
            .into_iter()
            .map(|p| ProviderSummary {
                id: p.id.clone(),
                name: p.name.clone(),
            })
            .collect())
    }

    async fn agent_resolve(&self, name: &str) -> Result<Option<AgentSummary>, String> {
        let agents = self.app.agents.read();
        Ok(agents.items.get(name).map(|a| AgentSummary {
            id: a.id.clone(),
            name: a.name.clone(),
            mode: serde_json::to_value(a.mode)
                .unwrap()
                .as_str()
                .unwrap_or("primary")
                .to_string(),
            hidden: a.hidden,
            description: a.description.clone(),
            model: a.model.clone(),
        }))
    }

    async fn session_cwd(&self, session_id: &str) -> Result<Option<SessionCwdInfo>, String> {
        let cwd = self
            .app
            .db
            .session_cwd_get(session_id)
            .map_err(|e| e.to_string())?;
        Ok(cwd.map(|c| SessionCwdInfo {
            kind: if c.environment.id == "local" {
                "local".to_string()
            } else {
                "machine".to_string()
            },
            environment_id: c.environment.id,
            absolute: c.absolute,
        }))
    }

    async fn session_set_cwd(
        &self,
        session_id: &str,
        cwd: Option<&SessionCwdInfo>,
    ) -> Result<(), String> {
        let stored = cwd.map(|c| oc_storage::session::SessionCwd {
            absolute: c.absolute.clone(),
            environment: oc_storage::session::SessionCwdEnvironment {
                id: c.environment_id.clone(),
            },
        });
        self.app
            .db
            .session_cwd_set(session_id, stored.as_ref())
            .map_err(|e| e.to_string())
    }

    async fn machine_cd_probe(
        &self,
        machine: &str,
        raw_path: &str,
        current_cwd: Option<&str>,
    ) -> MachineCdProbe {
        use crate::environment::{EnvironmentDriver, EnvironmentError, FileType};
        use crate::machine::MachinesError;

        let driver = match self.app.machines.get(machine) {
            Ok(d) => d,
            Err(MachinesError::NotFound { .. }) => {
                return MachineCdProbe::UnknownMachine(machine.to_string());
            }
            Err(err) => return MachineCdProbe::Failed(err.to_string()),
        };
        let Some(hello) = driver.hello() else {
            return MachineCdProbe::Offline(machine.to_string());
        };
        let base = current_cwd.unwrap_or(&hello.home);
        let abs = resolve_posix_path(base, raw_path, &hello.home);
        match driver.stat(&abs).await {
            Ok(info) if info.kind == FileType::Directory => MachineCdProbe::Directory {
                absolute: abs,
                home: hello.home,
            },
            Ok(_) => MachineCdProbe::NotDirectory(abs),
            Err(EnvironmentError::NotFound { .. }) => MachineCdProbe::NotFound(abs),
            Err(EnvironmentError::WrongKind { .. }) => MachineCdProbe::NotDirectory(abs),
            Err(err) => MachineCdProbe::Failed(err.to_string()),
        }
    }
}

fn resolve_posix_path(base: &str, raw: &str, home: &str) -> String {
    let expanded = if raw == "~" {
        home.to_string()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        format!("{}/{rest}", home.trim_end_matches('/'))
    } else if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("{}/{raw}", base.trim_end_matches('/'))
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in expanded.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", stack.join("/"))
    }
}

fn skill_info(id: &str, remote: &oc_mcp::skills::McpSkill) -> Result<SkillInfo, String> {
    let (mut registered, _) = crate::mcp::skills::register(std::slice::from_ref(remote));
    let mut skill = registered
        .pop()
        .ok_or_else(|| format!("MCP skill {id} is not manifest-backed"))?;
    skill.id = id.to_string();
    skill.name = id.to_string();
    skill.path = PathBuf::from(format!("skill://{id}/SKILL.md"));
    Ok(SkillInfo {
        id: skill.id,
        name: skill.name,
        description: skill.description,
        path: skill.path,
        content: skill.content,
        files: skill.files,
    })
}

/// A catalog model as the `opencode_models` tool lists it.
fn model_summary(model: &oc_ai::catalog::ModelInfo) -> ModelSummary {
    ModelSummary {
        provider_id: model.provider_id.clone(),
        id: model.id.clone(),
        name: model.name.clone(),
        family: model.family.clone(),
        released: model.time.released,
        variants: model.variants.iter().map(|v| v.id.clone()).collect(),
        cost: serde_json::to_value(&model.cost).unwrap_or(Value::Array(vec![])),
        status: serde_json::to_value(model.status)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| "active".into()),
        input: model.capabilities.input.clone(),
    }
}

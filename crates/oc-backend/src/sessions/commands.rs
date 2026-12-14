//! Skill activation, slash commands (native, plugin, MCP, config and goal), subagent commands and
//! `session.background`.

use std::sync::Arc;

use oc_core::inbox::Scope;
use oc_core::session::CreateInput;
use oc_schema::event::SessionEvent;
use oc_schema::types::{ModelRef, SessionInfo};
use oc_server::{ApiError, generated as api};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{defect_chain, from_json};

use super::{delivery, session_error};

/// What a config command resolved to: a subagent run, or prompt text with optional agent/model switches.
enum ConfigCommand {
    Subagent {
        agent: Option<String>,
        model: Option<ModelRef>,
        description: String,
        text: String,
    },
    Prompt {
        text: String,
        agent: Option<String>,
        model: Option<ModelRef>,
    },
}

impl Engine {
    pub async fn activate_skill(
        &self,
        id: &str,
        skill_id: &str,
        resume: Option<bool>,
    ) -> Result<(), ApiError> {
        let (_, loc) = self.session_scope(id).await?;
        let skills = self.skills(&loc).await;
        let Some(skill) = skills.into_iter().find(|s| s.id == skill_id) else {
            return Err(ApiError::skill_not_found(skill_id));
        };
        self.app
            .bus
            .commit_one(SessionEvent::SkillActivated {
                session_id: id.into(),
                id: skill.id,
                name: skill.name,
                text: skill.content,
            })
            .map_err(defect_chain)?;
        if resume != Some(false)
            && let Some(c) = self.app.coordinator.get().cloned()
        {
            let key = id.to_string();
            tokio::spawn(async move {
                c.run(&key).await;
            });
        }
        Ok(())
    }

    pub async fn command(&self, id: &str, body: api::SessionCommandBody) -> Result<(), ApiError> {
        let (session, loc) = self.session_scope(id).await?;
        // `SessionCommand.execute`: `Plugin.awaitActivation`, then `Command.execute`.
        self.app.plugins.await_activation(&loc.key).await;
        let commands = self.commands(&loc).await;
        let Some((_, def)) = commands.get(&body.name) else {
            return Err(ApiError::command_not_found(
                &body.name,
                format!("Command not found: {}", body.name),
            ));
        };
        if let crate::catalog::CommandDef::Plugin(handle) = def {
            let mut prompt = json!({ "text": body.text });
            if let Some(f) = &body.files {
                prompt["files"] = serde_json::to_value(f).unwrap_or_default();
            }
            if let Some(a) = &body.agents {
                prompt["agents"] = serde_json::to_value(a).unwrap_or_default();
            }
            if let Some(sk) = &body.skills {
                prompt["skills"] = serde_json::to_value(sk).unwrap_or_default();
            }
            let delivery = body
                .delivery
                .as_ref()
                .map(|d| serde_json::to_value(d).unwrap_or_default())
                .unwrap_or(json!("steer"));
            let invocation = json!({ "sessionID": id, "prompt": prompt, "delivery": delivery });
            return self
                .app
                .plugins
                .execute_command(&loc.key, handle, invocation)
                .await
                .map_err(|message| {
                    tracing::error!(
                        command = body.name,
                        error = message,
                        "command execution failed"
                    );
                    ApiError::command_execution(&body.name, message)
                });
        }
        self.run_command(id, session, loc.clone(), def, body).await
    }

    /// A native command invoked by a plugin through its `rs:command.<name>` handle.
    pub async fn native_command(
        &self,
        _directory: &str,
        name: &str,
        invocation: Value,
    ) -> Result<(), ApiError> {
        let id = invocation
            .get("sessionID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let (session, loc) = self.session_scope(&id).await?;
        let commands = self.native_commands(&loc).await;
        let Some((_, def)) = commands.get(name) else {
            return Err(ApiError::command_not_found(
                name,
                format!("Command not found: {name}"),
            ));
        };
        let prompt = invocation.get("prompt").cloned().unwrap_or_default();
        let body = api::SessionCommandBody {
            name: name.to_string(),
            text: prompt
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            files: prompt
                .get("files")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok()),
            agents: prompt
                .get("agents")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok()),
            skills: prompt
                .get("skills")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok()),
            delivery: invocation
                .get("delivery")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok()),
        };
        self.run_command(&id, session, loc.clone(), def, body).await
    }

    async fn run_command(
        &self,
        id: &str,
        session: oc_schema::types::SessionInfo,
        loc: Arc<crate::locations::Loc>,
        def: &crate::catalog::CommandDef,
        body: api::SessionCommandBody,
    ) -> Result<(), ApiError> {
        let name = body.name.clone();
        let failed = |message: String| {
            tracing::error!(command = name, error = message, "command execution failed");
            ApiError::command_execution(&name, message)
        };
        let project_dir = loc.project_directory().display().to_string();
        let mut agent_switch: Option<String> = None;
        let mut model_switch: Option<ModelRef> = None;
        let text = match def {
            crate::catalog::CommandDef::Plugin(_) => {
                return Err(failed("Plugin commands run in the plugin host".into()));
            }
            crate::catalog::CommandDef::Goal => {
                return self.goal_command(id, body).await.map_err(failed);
            }
            crate::catalog::CommandDef::Automation => {
                oc_core::automation::COMMAND_TEMPLATE.replace("$ARGUMENTS", body.text.trim())
            }
            crate::catalog::CommandDef::Init => crate::catalog::append(
                &crate::catalog::PROMPT_INITIALIZE.replace("${path}", &project_dir),
                &body.text,
            ),
            crate::catalog::CommandDef::Review => crate::catalog::append(
                &crate::catalog::PROMPT_REVIEW.replace("${path}", &project_dir),
                &body.text,
            ),
            crate::catalog::CommandDef::Mcp(prompt) => {
                self.mcp_prompt_text(&loc, prompt, &body, &failed).await?
            }
            crate::catalog::CommandDef::Config(command) => {
                match self
                    .config_command_text(&loc, &session, command, &name, &body, &failed)
                    .await?
                {
                    ConfigCommand::Subagent {
                        agent,
                        model,
                        description,
                        text,
                    } => {
                        return self
                            .subagent_command(&loc, &session, agent, model, description, text, body)
                            .await
                            .map_err(|e| match e {
                                e @ ApiError::Typed { .. } => e,
                                other => failed(other.to_string()),
                            });
                    }
                    ConfigCommand::Prompt { text, agent, model } => {
                        agent_switch = agent;
                        model_switch = model;
                        text
                    }
                }
            }
        };
        if let Some(a) = agent_switch {
            self.app
                .sessions
                .switch_agent(id, &a)
                .map_err(session_error)?;
        }
        if let Some(m) = model_switch {
            self.app
                .sessions
                .switch_model(id, m)
                .map_err(session_error)?;
        }
        let prompt = api::SessionPromptBody {
            id: None,
            text,
            files: body.files,
            agents: body.agents,
            skills: body.skills,
            metadata: None,
            delivery: body.delivery,
            resume: None,
        };
        self.prompt(id, prompt)
            .await
            .map(|_| ())
            .map_err(|e| match e {
                e @ ApiError::Typed { .. } => e,
                other => failed(other.to_string()),
            })
    }

    /// Renders an MCP prompt command into the prompt text.
    async fn mcp_prompt_text(
        &self,
        loc: &Arc<crate::locations::Loc>,
        prompt: &oc_mcp::Prompt,
        body: &api::SessionCommandBody,
        failed: &(dyn Fn(String) -> ApiError + Sync),
    ) -> Result<String, ApiError> {
        let args = oc_config::template::parse_arguments(&body.text);
        let map: indexmap::IndexMap<String, String> = prompt
            .arguments
            .iter()
            .enumerate()
            .map(|(i, a)| (a.name.clone(), args.get(i).cloned().unwrap_or_default()))
            .collect();
        let manager = self
            .mcp(loc)
            .await
            .ok_or_else(|| failed("MCP is not available".into()))?;
        let result = manager
            .prompt(&prompt.server, &prompt.name, Some(map))
            .await
            .map_err(|e| failed(e.to_string()))?;
        let Some(result) = result else {
            return Err(failed(format!(
                "MCP prompt not found: {}:{}",
                prompt.server, prompt.name
            )));
        };
        Ok(result
            .messages
            .iter()
            .map(|m| crate::catalog::prompt_message_text(m.get("content").unwrap_or(&Value::Null)))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string())
    }

    /// Evaluates a config command's template and resolves its agent and model.
    async fn config_command_text(
        &self,
        loc: &Arc<crate::locations::Loc>,
        session: &SessionInfo,
        command: &oc_config::schema::Command,
        name: &str,
        body: &api::SessionCommandBody,
        failed: &(dyn Fn(String) -> ApiError + Sync),
    ) -> Result<ConfigCommand, ApiError> {
        let agent = command.agent.clone();
        let agents = self.agents(loc).await;
        let agent_info = agent.as_ref().and_then(|a| agents.items.get(a)).cloned();
        if let Some(a) = &agent
            && agent_info.is_none()
        {
            return Err(failed(format!("Agent not found: {a}")));
        }
        let model = match &command.model {
            Some(m) => Some(ModelRef {
                id: m.model.clone(),
                provider_id: m.provider_id.clone(),
                variant: m.variant.clone(),
            }),
            None => agent_info.as_ref().and_then(|a| a.model.clone()),
        };
        let subagent = command.subagent.or(command.subtask).unwrap_or(false)
            || agent_info
                .as_ref()
                .is_some_and(|a| a.mode == oc_core::agent::Mode::Subagent);
        let shell = crate::catalog::template_shell(loc);
        let cwd = loc.directory().to_path_buf();
        let text = oc_config::template::evaluate(&command.template, &body.text, |source| {
            let shell = shell.clone();
            let cwd = cwd.clone();
            async move {
                let out = tokio::process::Command::new(&shell)
                    .arg("-c")
                    .arg(&source)
                    .current_dir(&cwd)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .await
                    .map_err(|e| e.to_string())?;
                let mut bytes = out.stdout;
                bytes.extend(out.stderr);
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
        })
        .await
        .map_err(failed)?;
        if subagent {
            let description = command
                .description
                .clone()
                .unwrap_or_else(|| name.to_string());
            return Ok(ConfigCommand::Subagent {
                agent,
                model,
                description,
                text,
            });
        }
        let agent = agent.filter(|a| session.agent.as_deref() != Some(a));
        Ok(ConfigCommand::Prompt { text, agent, model })
    }

    /// `Session.background`: moves backgroundable jobs; without a job service nothing is running.
    /// `Session.background`: move blocking jobs into background observation and tell the model.
    pub async fn background(&self, id: &str) -> Result<(), ApiError> {
        self.session(id)?;
        let jobs = self.app.jobs.background_all(id, None);
        if jobs.is_empty() {
            return Ok(());
        }
        let mut lines = vec![
            "User requested that active blocking work be moved to the background.".to_string(),
            String::new(),
            "Backgrounded work:".to_string(),
        ];
        for job in &jobs {
            let title = job
                .title
                .clone()
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| job.id.clone());
            lines.push(format!("- {}: {}", job.kind, title));
        }
        lines.push(String::new());
        lines.push("The backgrounded work is still unfinished. Move on to other work if you can. If there is nothing else useful to do, finish your response. Do not wait, sleep, poll, or report the backgrounded work as complete until a later completion notification is added to the conversation.".to_string());
        // The route runs outside any location since 2.2, so the admitted input's events carry none.
        oc_core::bus::without_location_async(self.app.sessions.synthetic(
            id,
            None,
            lines.join("\n"),
            None,
            None,
            None,
        ))
        .await
        .map_err(session_error)?;
        if self.session(id)?.revert.is_none() {
            self.wake(id, Scope::Input);
        }
        Ok(())
    }

    /// The `goal` command (`GoalPlugin` `execute`): write the goal, then admit what it asks for through the
    /// session API (`ctx.session.prompt` / `ctx.session.synthetic`).
    async fn goal_command(&self, id: &str, body: api::SessionCommandBody) -> Result<(), String> {
        let Some(runner) = self.runner.clone() else {
            return Err("Session runner is not available".into());
        };
        let attached = body.files.as_ref().is_some_and(|f| !f.is_empty())
            || body.agents.as_ref().is_some_and(|a| !a.is_empty())
            || body.skills.as_ref().is_some_and(|s| !s.is_empty());
        let error = |e: ApiError| e.to_string();
        match runner.goal_command(id, &body.text, attached).await? {
            oc_core::goal::Admit::None => Ok(()),
            oc_core::goal::Admit::Prompt { text, metadata } => {
                let prompt = api::SessionPromptBody {
                    id: None,
                    text,
                    files: body.files,
                    agents: body.agents,
                    skills: body.skills,
                    metadata: Some(from_json(Value::Object(metadata)).map_err(error)?),
                    delivery: body.delivery,
                    resume: None,
                };
                self.prompt(id, prompt).await.map(|_| ()).map_err(error)
            }
            oc_core::goal::Admit::Synthetic {
                text,
                description,
                metadata,
                delivery,
            } => {
                let delivery = if delivery {
                    self::delivery(body.delivery)
                } else {
                    None
                };
                runner
                    .goal_synthetic(id, text, description, metadata, delivery)
                    .await
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// Config command run as a subagent: child session + background `SubagentJob`.
    #[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
    async fn subagent_command(
        &self,
        loc: &crate::locations::Loc,
        parent: &SessionInfo,
        agent: Option<String>,
        model: Option<ModelRef>,
        description: String,
        text: String,
        body: api::SessionCommandBody,
    ) -> Result<(), ApiError> {
        let wanted = agent.clone().or(parent.agent.clone());
        let selected = self
            .agents(loc)
            .await
            .select(wanted.as_deref())
            .cloned()
            .ok_or_else(|| {
                ApiError::defect(format!("Agent not found: {}", wanted.unwrap_or_default()))
            })?;
        let child = self
            .app
            .sessions
            .create(CreateInput {
                parent_id: Some(parent.id.clone()),
                title: Some(description.clone()),
                agent: Some(selected.id.clone()),
                model: model.or(selected.model.clone()).or(parent.model.clone()),
                ..Default::default()
            })
            .await
            .map_err(session_error)?;
        let prompt = api::SessionPromptBody {
            id: None,
            text: [oc_config::sources::SUBAGENT_PREFIX, &text].join("\n"),
            files: body.files,
            agents: body.agents,
            skills: body.skills,
            metadata: None,
            delivery: None,
            resume: Some(false),
        };
        self.prompt(&child.id, prompt).await?;
        let recovery = oc_tools::host::JobRecovery::Subagent {
            parent_session_id: parent.id.clone(),
            child_session_id: child.id.clone(),
            agent: selected.id.clone(),
            description,
            outstanding: None,
        };
        oc_core::job::start_subagent(&self.app, recovery, None);
        Ok(())
    }
}

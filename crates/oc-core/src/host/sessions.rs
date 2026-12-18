//! Session operations the host exposes to tools: lookup, creation, prompting, metadata and working directory.

use super::CoreHost;
use oc_schema::types::ModelRef;
use oc_tools::host::*;
use serde_json::Value;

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

impl CoreHost {
    pub(super) async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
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

    pub(super) async fn session_create(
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

    pub(super) async fn session_create_independent(
        &self,
        directory: &str,
        title: Option<&str>,
        agent: Option<&str>,
        model: Option<ModelRef>,
        prompt: Option<&str>,
    ) -> Result<SessionSummary, String> {
        let s = self
            .app
            .sessions
            .create(crate::session::CreateInput {
                parent_id: None,
                location: Some(oc_schema::types::LocationRef {
                    directory: directory.into(),
                    workspace_id: None,
                }),
                title: title.map(Into::into),
                agent: agent.map(Into::into),
                model,
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?;
        if let Some(text) = prompt {
            self.session_prompt(&s.id, text, Some(true)).await?;
        }
        Ok(SessionSummary {
            id: s.id,
            parent_id: s.parent_id,
            agent: s.agent,
            model: s.model,
            directory: s.location.directory,
        })
    }

    pub(super) async fn session_switch_agent(
        &self,
        session_id: &str,
        agent: &str,
    ) -> Result<(), String> {
        self.app
            .sessions
            .switch_agent(session_id, agent)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn session_switch_model(
        &self,
        session_id: &str,
        model: ModelRef,
    ) -> Result<(), String> {
        self.app
            .sessions
            .switch_model(session_id, model)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn session_prompt(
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

    pub(super) async fn session_search(
        &self,
        input: Value,
        project_id: &str,
    ) -> Result<Value, String> {
        crate::session::search::search(&self.app.db, &input, project_id)
    }

    pub(super) async fn session_read(&self, input: Value) -> Result<Value, String> {
        crate::session::search::read(&self.app.db, &input)
    }

    pub(super) async fn session_children(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<String>, String> {
        self.app.db.with(|c| {
            let mut s = c.prepare("SELECT id FROM session_v2 WHERE parent_id = ? ORDER BY time_updated DESC, id DESC LIMIT ?")?;
            s.query_map(rusqlite::params![session_id, limit as i64], |r| r.get::<_, String>(0))?.collect()
        }).map_err(|e| e.to_string())
    }

    pub(super) async fn session_cancel_jobs(&self, session_id: &str) -> Result<(), String> {
        self.app.jobs.cancel_session(session_id);
        Ok(())
    }

    pub(super) async fn session_interrupt(&self, session_id: &str) -> Result<(), String> {
        if let Some(c) = self.app.coordinator.get() {
            c.interrupt(session_id, Some(crate::coordinator::Reason::User), false)
                .await;
        }
        Ok(())
    }

    pub(super) async fn session_rename(&self, session_id: &str, title: &str) -> Result<(), String> {
        self.app
            .sessions
            .rename(session_id, title)
            .map_err(|e| e.to_string())
    }

    pub(super) async fn session_move(
        &self,
        session_id: &str,
        directory: &str,
    ) -> Result<(), String> {
        let Some(mover) = self.app.session_mover.get() else {
            return Err("Session moves are not available".into());
        };
        mover(session_id.to_string(), directory.to_string()).await
    }

    pub(super) async fn session_synthetic(&self, m: SyntheticMessage) -> Result<(), String> {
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

    pub(super) async fn session_environment(
        &self,
        session_id: &str,
    ) -> Option<std::collections::HashMap<String, String>> {
        self.app.environments.lock().get(session_id).cloned()
    }

    pub(super) async fn session_cwd(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionCwdInfo>, String> {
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

    pub(super) async fn session_set_cwd(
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

    pub(super) async fn machine_cd_probe(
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

    pub(super) async fn shell_create_before(
        &self,
        invocation: &mut ShellInvocation,
    ) -> Result<(), String> {
        match &self.location {
            Some(key) => {
                self.app.plugins.shell_before(key, invocation).await?;
                // `env_secrets` (2.5.1): inject the location's stored secrets
                // into the shell environment, after plugin hooks have run.
                if let Some(project_id) = &self.env_secret_project
                    && let Ok(resolved) = crate::env_secret::resolve(&self.app.db, project_id)
                {
                    invocation.env.extend(resolved);
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub(super) async fn env_secret_summaries_impl(
        &self,
        project_id: &str,
    ) -> Result<Vec<(String, String)>, String> {
        crate::env_secret::list(&self.app.db, None, Some(project_id))
            .map(|rows| rows.into_iter().map(|s| (s.name, s.scope)).collect())
            .map_err(|e| e.to_string())
    }

    pub(super) async fn scrub_env_secrets_impl(
        &self,
        project_id: &str,
        result: &mut Result<oc_tools::tool::ToolResult, oc_tools::tool::ToolError>,
    ) -> Result<(), String> {
        if self.env_secret_project.is_none() {
            return Ok(());
        }
        let redactor = self.app.env_secret_redactor(project_id)?;
        if !redactor.active() {
            return Ok(());
        }
        match result {
            Ok(r) => {
                for content in &mut r.content {
                    if let oc_schema::types::ToolContent::Text { text } = content {
                        *text = redactor.text(text);
                    }
                }
                if let Some(output) = &r.output {
                    r.output = Some(redactor.value(output));
                }
                if let Some(metadata) = &r.metadata {
                    let scrubbed = redactor.value(&serde_json::Value::Object(metadata.clone()));
                    if let serde_json::Value::Object(map) = scrubbed {
                        r.metadata = Some(map);
                    }
                }
            }
            Err(e) if e.kind == oc_tools::tool::ToolErrorKind::Failure => {
                e.message = redactor.text(&e.message);
                if let Some(metadata) = &e.metadata {
                    let scrubbed = redactor.value(&serde_json::Value::Object((**metadata).clone()));
                    if let serde_json::Value::Object(map) = scrubbed {
                        e.metadata = Some(Box::new(map));
                    }
                }
                // The cause is dropped on purpose: a defect's message can hold the raw value.
                e.cause = None;
            }
            Err(_) => {}
        }
        Ok(())
    }
}

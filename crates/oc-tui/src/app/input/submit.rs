//! Prompt submission (spec §4.9).

use crate::api::Client;
use crate::api::types::{AgentInfo, LocationRef, ModelRef};
use crate::app::{App, Route, Toast};
use serde_json::{Value, json};
use std::collections::HashMap;

impl App {
    pub fn submit(&mut self, delivery: &str) {
        if self.autocomplete.is_some() {
            return;
        }
        let text = self.editor.text.clone();
        let trimmed = text.trim().to_string();
        let shell = self.editor.shell;
        let sid = self.session_id().map(|s| s.to_string());
        if trimmed.is_empty() {
            if sid.is_none() || shell || delivery == "queue" {
                return;
            }
            // Empty Enter steers the first queued prompt.
            if let (Some(s), Some(q)) = (sid.clone(), self.queued_prompts().first().cloned()) {
                let c = self.client.clone();
                self.call(
                    async move { c.inbox_update(&s, &q.id, "steer").await },
                    |_, _| {},
                );
            }
            return;
        }
        if matches!(trimmed.as_str(), "exit" | "quit" | ":q") {
            if delivery == "queue" {
                self.toast(Toast::new("warning", "This prompt cannot be queued"));
                return;
            }
            self.quit = true;
            return;
        }
        let input_text = self.editor.input_text();
        // Argument slash commands.
        if self.submit_arg_command(&trimmed, delivery) {
            return;
        }
        if shell && delivery == "queue" {
            self.toast(Toast::new("warning", "This prompt cannot be queued"));
            return;
        }
        let Some((agent, model)) = self.submit_agent_model(shell) else {
            return;
        };
        let mut entry = self.editor.info();
        entry.mode = Some(if shell {
            "shell".into()
        } else {
            "normal".into()
        });
        let (files, agents, skills) = self.editor.api_parts();
        let files = crate::util::paths::prompt_files_for_server(files, self.opts.local_server);
        self.history.append(entry);
        self.editor = crate::ui::prompt::Editor::new();
        self.autocomplete = None;
        // `session.submit_scroll: "keep"` (2.2.7) leaves the transcript where it is.
        if let Some(s) = sid.clone()
            && !self.config.submit_keeps_scroll()
        {
            self.view(&s).scroll_from_bottom = 0;
        }
        let variant = self.current_variant();
        let model_ref = model.map(|mut m| {
            m.variant = variant.clone();
            m
        });
        // Create the session first when on home.
        let (sid, created) = match sid {
            Some(s) => (s, false),
            None => (self.admit_new_session(&agent, model_ref.clone()), true),
        };
        let c = self.client.clone();
        let agent_id = agent.id.clone();
        let session_agent = self.store.session(&sid).and_then(|s| s.agent.clone());
        let session_model = self.store.session(&sid).and_then(|s| s.model.clone());
        let env = self.opts.environment.clone();
        let dir = self.location_dir();
        let server_cmd = self.server_command(&trimmed);
        let msg_id = crate::util::message_id();
        if !shell && server_cmd.is_none() {
            self.store.admit_prompt_files(
                &sid,
                &msg_id,
                &input_text,
                json!(agents),
                &files,
                delivery,
            );
        }
        self.turn_begin(&sid);
        let sid_nav = sid.clone();
        let revert = self
            .store
            .session(&sid)
            .and_then(|s| s.revert.clone())
            .is_some();
        let plan = SendPlan {
            c,
            sid: sid.clone(),
            mid: msg_id.clone(),
            created,
            shell,
            agent_id,
            dir,
            model: model_ref.clone(),
            env,
            session_agent,
            session_model,
            server_cmd,
            input_text,
            delivery: delivery.to_string(),
            files,
            agents,
            skills,
            revert,
        };
        // The failure toast's title follows the step that failed (`newSession.recover`, `fail`, `attempt`).
        let phase = std::sync::Arc::new(std::sync::Mutex::new("Failed to send prompt"));
        let phase2 = phase.clone();
        let set = move |title: &'static str| *phase2.lock().unwrap() = title;
        self.spawn(send_prompt(plan, set), move |app, r| {
            app.turn_acked(&sid, r.is_ok(), shell);
            if let Err(e) = r {
                app.store.rollback_prompt(&sid, &msg_id);
                if created && app.store.outbox.remove(&sid) {
                    app.store.remove_session(&sid);
                    if app.session_id() == Some(sid.as_str()) {
                        app.navigate(Route::Home);
                    }
                }
                let title = *phase.lock().unwrap();
                app.toast(Toast::new("error", crate::api::error_message(&e)).title(title));
            }
        });
        if let Some(m) = &model_ref {
            self.models.add_recent(&m.provider_id, &m.id);
        }
        if created {
            self.navigate(Route::Session(sid_nav));
        }
    }

    /// Admits a new session at the current location for a prompt sent from home; returns its id.
    fn admit_new_session(&mut self, agent: &AgentInfo, model: Option<ModelRef>) -> String {
        let id = crate::util::session_id();
        let location = LocationRef {
            directory: self.location_dir(),
            workspace_id: None,
        };
        self.store
            .admit_session(&id, location.clone(), Some(agent.id.clone()), model);
        id
    }

    /// `(name, args)` when the prompt is `/name args` for a server command of this location.
    fn server_command(&self, trimmed: &str) -> Option<(String, String)> {
        trimmed.strip_prefix('/').and_then(|r| {
            let name = r.split_whitespace().next().unwrap_or("");
            self.loc()
                .and_then(|l| l.commands.clone())
                .unwrap_or_default()
                .into_iter()
                .find(|c| c.name == name)
                .map(|c| (c.name, r[name.len()..].trim().to_string()))
        })
    }

    /// Runs a `/name args` command that takes arguments; true when the prompt was one (handled).
    fn submit_arg_command(&mut self, trimmed: &str, delivery: &str) -> bool {
        let Some(rest) = trimmed.strip_prefix('/') else {
            return false;
        };
        let (name, args) = rest
            .split_once(' ')
            .map(|(a, b)| (a.to_string(), Some(b.to_string())))
            .unwrap_or((rest.to_string(), None));
        let Some(c) = self.commands().into_iter().find(|c| {
            c.args && (c.slash == Some(name.as_str()) || c.aliases.contains(&name.as_str()))
        }) else {
            return false;
        };
        if delivery == "queue" {
            self.toast(Toast::new("warning", "This prompt cannot be queued"));
            return true;
        }
        self.history.reset();
        self.editor.clear();
        self.run_command(&c.id, Some(args.unwrap_or_default()));
        true
    }

    /// The agent and model to send with; `None` (after a warning toast) when the prompt cannot be sent.
    fn submit_agent_model(&mut self, shell: bool) -> Option<(AgentInfo, Option<ModelRef>)> {
        let Some(agent) = self.current_agent() else {
            self.toast(
                Toast::new("warning", "Connect an integration to send prompts").duration(3000),
            );
            return None;
        };
        let model = self.current_model();
        if model.is_none() && !shell {
            // `promptModelWarning`: with nothing connected, the integration list opens too.
            self.toast(
                Toast::new("warning", "Connect an integration to send prompts").duration(3000),
            );
            if !self.has_connected_provider() {
                self.open_integrations(false, None, false);
            }
            return None;
        }
        if let Some(m) = &model
            && !shell
            && !self.model_valid(m)
        {
            self.toast(
                Toast::new(
                    "warning",
                    format!(
                        "{}/{} is not available in this session's location",
                        m.provider_id, m.id
                    ),
                )
                .title("Model unavailable"),
            );
            return None;
        }
        Some((agent, model))
    }
}

/// Everything the background send of one prompt needs.
struct SendPlan {
    c: Client,
    sid: String,
    mid: String,
    /// The session is new and must be created first.
    created: bool,
    shell: bool,
    agent_id: String,
    dir: String,
    model: Option<ModelRef>,
    env: HashMap<String, String>,
    session_agent: Option<String>,
    session_model: Option<ModelRef>,
    /// `(name, args)` of a server command.
    server_cmd: Option<(String, String)>,
    input_text: String,
    delivery: String,
    files: Vec<Value>,
    agents: Vec<Value>,
    skills: Vec<Value>,
    revert: bool,
}

/// Sends the prompt (creating the session, switching agent/model, committing a revert as needed); `set` names
/// the step for the failure toast.
async fn send_prompt(p: SendPlan, set: impl Fn(&'static str)) -> anyhow::Result<()> {
    let SendPlan {
        c,
        sid,
        mid,
        created,
        shell,
        agent_id,
        dir,
        model,
        env,
        session_agent,
        session_model,
        server_cmd,
        input_text,
        delivery,
        files,
        agents,
        skills,
        revert,
    } = p;
    if created {
        set("Creating a session failed");
        let mut body = json!({ "id": sid, "agent": agent_id, "location": { "directory": dir } });
        if let Some(m) = &model {
            body["model"] = serde_json::to_value(m)?;
        }
        c.session_create(body).await?;
        set("Failed to set up session");
        if !env.is_empty() {
            c.environment(&sid, serde_json::to_value(&env)?).await?;
        }
    }
    if shell {
        if !created {
            set("Failed to run shell command");
        }
        c.shell(&sid, &input_text).await?;
        return Ok(());
    }
    if !created {
        set(if server_cmd.is_some() {
            "Failed to run command"
        } else {
            "Failed to prepare session"
        });
    }
    if session_agent.as_deref() != Some(agent_id.as_str()) && !created {
        c.switch_agent(&sid, &agent_id).await?;
    }
    if let Some(m) = &model
        && session_model.as_ref() != Some(m)
        && !created
    {
        c.switch_model(&sid, m).await.map_err(|e| {
            anyhow::anyhow!("Failed to switch model: {}", crate::api::error_message(&e))
        })?;
    }
    if let Some((name, args)) = server_cmd {
        let mut body = json!({ "name": name, "text": args, "delivery": delivery });
        if !files.is_empty() {
            body["files"] = json!(files);
        }
        if !agents.is_empty() {
            body["agents"] = json!(agents);
        }
        if !skills.is_empty() {
            body["skills"] = json!(skills);
        }
        c.command(&sid, body).await?;
        return Ok(());
    }
    if revert {
        if !created {
            set("Failed to commit revert");
        }
        c.revert_commit(&sid).await?;
    }
    if !created {
        set("Failed to send prompt");
    }
    let mut body = json!({ "id": mid, "text": input_text, "delivery": delivery });
    if !files.is_empty() {
        body["files"] = json!(files);
    }
    if !agents.is_empty() {
        body["agents"] = json!(agents);
    }
    if !skills.is_empty() {
        body["skills"] = json!(skills);
    }
    c.prompt(&sid, body).await?;
    Ok(())
}

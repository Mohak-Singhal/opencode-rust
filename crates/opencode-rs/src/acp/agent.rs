//! ACP session agent state and request orchestration.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::protocol::{
    Attached, Catalog, Change, R, Selection, available_commands, classify, config_options,
    directory_rules, find_model, fs_resolve, listed_directories, resolve_change, s, variant_ids,
};
use super::turn::parse_steering;
use super::{AcpError, Agent, DIRECTORIES_KEY};
use crate::client::{ClientError, Req};

impl Agent {
    pub(super) async fn read_catalog(&self, cwd: &str) -> R<Catalog> {
        let dir = cwd.to_string();
        let c = &self.client;
        let (models, default, agents, commands) = tokio::join!(
            c.call("model.list", Req::new().location(&dir)),
            c.call("model.default", Req::new().location(&dir)),
            c.call("agent.list", Req::new().location(&dir)),
            c.call("command.list", Req::new().location(&dir)),
        );
        let load = |r: Result<Value, ClientError>| -> R<Vec<Value>> {
            match r {
                Ok(v) => Ok(v
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()),
                Err(e) if e.is_transport() => Err(AcpError::server_unavailable()),
                Err(_) => Err(AcpError::defect()),
            }
        };
        let models: Vec<Value> = load(models)?
            .into_iter()
            .filter(|m| m.get("enabled").and_then(Value::as_bool) != Some(false))
            .collect();
        let default = match default {
            Ok(v) => v.get("data").cloned().filter(|d| !d.is_null()),
            Err(e) if e.is_transport() => return Err(AcpError::server_unavailable()),
            Err(_) => return Err(AcpError::defect()),
        };
        let not_ready = |what: &str| {
            AcpError::service_failure(
                if what == "models" {
                    "No models are available"
                } else {
                    "No primary agents are available"
                },
                None,
                Some("CatalogNotReady"),
            )
        };
        let chosen = match default {
            Some(d) => find_model(
                &Catalog {
                    models: models.clone(),
                    default_model: Value::Null,
                    modes: vec![],
                    default_mode: String::new(),
                    commands: vec![],
                },
                s(&d, "providerID"),
                s(&d, "id"),
            )
            .cloned()
            .ok_or_else(|| not_ready("models"))?,
            None => models.first().cloned().ok_or_else(|| not_ready("models"))?,
        };
        let mut default_model =
            json!({"providerID": chosen.get("providerID"), "id": chosen.get("id")});
        if variant_ids(&chosen).iter().any(|v| v == "default") {
            default_model["variant"] = json!("default");
        }
        let agents: Vec<Value> = load(agents)?
            .into_iter()
            .filter(|a| {
                s(a, "mode") != "subagent" && a.get("hidden").and_then(Value::as_bool) != Some(true)
            })
            .collect();
        let first = agents.first().ok_or_else(|| not_ready("agents"))?;
        let default_mode = s(first, "id").to_string();
        let modes = agents.iter().map(|a| json!({"id": a.get("id"), "name": a.get("name"), "description": a.get("description")})).collect();
        let commands = load(commands)?
            .into_iter()
            .filter(|c| s(c, "name") != "compact")
            .collect();
        Ok(Catalog {
            models,
            default_model,
            modes,
            default_mode,
            commands,
        })
    }

    pub(super) async fn load_catalog(&self, cwd: &str) -> R<Catalog> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match self
                .client
                .call("plugin.list", Req::new().location(cwd))
                .await
            {
                Ok(v)
                    if v.get("data")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty()) =>
                {
                    break;
                }
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match self.read_catalog(cwd).await {
                Err(e)
                    if e.data.get("errorName") == Some(&json!("CatalogNotReady"))
                        && tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                other => return other,
            }
        }
    }

    pub(super) async fn catalog(&self, cwd: &str) -> R<Catalog> {
        let key = fs_resolve(cwd);
        let mut cache = self.catalogs.lock().await;
        if let Some(c) = cache.get(&key) {
            return Ok(c.clone());
        }
        let c = self.load_catalog(cwd).await?;
        cache.insert(key, c.clone());
        Ok(c)
    }

    pub(super) async fn reload(&self, cwd: &str) -> R<Catalog> {
        let c = self.load_catalog(cwd).await?;
        self.catalogs
            .lock()
            .await
            .insert(fs_resolve(cwd), c.clone());
        Ok(c)
    }

    pub(super) async fn get_session(&self, id: &str, cwd: &str) -> R<Value> {
        if !id.starts_with("ses") {
            return Err(AcpError::invalid_request(
                "Invalid session ID",
                Some("sessionID"),
            ));
        }
        let session = self
            .client
            .call("session.get", Req::new().path("sessionID", id))
            .await
            .map_err(classify)?
            .get("data")
            .cloned()
            .unwrap_or(Value::Null);
        if fs_resolve(cwd)
            != fs_resolve(s(
                session.get("location").unwrap_or(&Value::Null),
                "directory",
            ))
        {
            return Err(AcpError::invalid_params(
                format!("session {id} does not belong to cwd: {cwd}"),
                json!({"sessionId": id, "cwd": cwd}),
            ));
        }
        Ok(session)
    }

    pub(super) async fn activate(&self, session: &Value, dirs: &[String]) -> R<()> {
        let previous = listed_directories(session);
        let owned = directory_rules(&previous);
        let current: Vec<Value> = session
            .get("permissions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut next = directory_rules(dirs);
        next.extend(current.iter().filter(|r| !owned.contains(r)).cloned());
        let mut body = Map::new();
        if next != current {
            body.insert("permissions".into(), Value::Array(next));
        }
        if previous != dirs {
            let mut meta = session
                .get("metadata")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            meta.remove(DIRECTORIES_KEY);
            if !dirs.is_empty() {
                meta.insert(DIRECTORIES_KEY.into(), json!(dirs));
            }
            body.insert("metadata".into(), Value::Object(meta));
        }
        if body.is_empty() {
            return Ok(());
        }
        self.client
            .call(
                "session.update",
                Req::new()
                    .path("sessionID", s(session, "id"))
                    .body(Value::Object(body)),
            )
            .await
            .map_err(classify)?;
        Ok(())
    }

    pub(super) fn check_mcp(servers: Option<&Value>) -> R<Vec<Value>> {
        let list = servers
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if list
            .iter()
            .any(|s| s.get("type").is_some_and(|t| t != "http"))
        {
            return Err(AcpError::invalid_request(
                "Only stdio and HTTP MCP servers are supported",
                Some("mcpServers"),
            ));
        }
        Ok(list)
    }

    pub(super) async fn attach(
        &self,
        session: &Value,
        cwd: &str,
        servers: &[Value],
    ) -> R<(String, Value, Catalog)> {
        let catalog = self.catalog(cwd).await?;
        let id = s(session, "id").to_string();
        let selection = Selection {
            model: session.get("model").filter(|m| !m.is_null()).cloned(),
            mode: session
                .get("agent")
                .and_then(Value::as_str)
                .map(String::from),
        };
        let options = config_options(&catalog, &selection);
        // Swap synchronously so concurrent attaches of one ID cannot both keep a scope.
        let replaced = self.sessions.lock().insert(
            id.clone(),
            Attached {
                cwd: cwd.to_string(),
                selection,
                scope: Arc::new(watch::channel(false).0),
            },
        );
        if let Some(old) = replaced {
            let _ = old.scope.send(true);
        }
        if let Err(e) = self.register_mcp(&id, cwd, servers).await {
            if let Some(a) = self.sessions.lock().remove(&id) {
                let _ = a.scope.send(true);
            }
            return Err(e);
        }
        Ok((id, options, catalog))
    }

    pub(super) fn after_attach(&self, id: &str, catalog: &Catalog) {
        self.conn.update(id, json!({"sessionUpdate": "available_commands_update", "availableCommands": available_commands(catalog)}));
    }

    pub(super) fn detach(&self, id: &str) {
        if let Some(a) = self.sessions.lock().remove(id) {
            let _ = a.scope.send(true);
        }
        self.mcp.lock().remove(id);
    }

    pub(super) fn selection(&self, id: &str) -> R<(String, Selection)> {
        self.sessions
            .lock()
            .get(id)
            .map(|a| (a.cwd.clone(), a.selection.clone()))
            .ok_or_else(|| AcpError::session_not_found(id))
    }

    pub(super) async fn select(&self, id: &str, config: &str, value: &str) -> R<()> {
        let attempt = async |catalog: &Catalog| -> R<Change> {
            let (_, sel) = self.selection(id)?;
            resolve_change(catalog, &sel, config, value)
        };
        let (cwd, _) = self.selection(id)?;
        let change = match attempt(&self.catalog(&cwd).await?).await {
            Err(e) if e.reloadable() => attempt(&self.reload(&cwd).await?).await?,
            other => other?,
        };
        match change {
            Change::Model(m) => {
                if let Some(a) = self.sessions.lock().get_mut(id) {
                    a.selection.model = Some(m.clone());
                }
                self.client
                    .call(
                        "session.switchModel",
                        Req::new().path("sessionID", id).body(json!({"model": m})),
                    )
                    .await
                    .map_err(classify)?;
            }
            Change::Mode(mode) => {
                if let Some(a) = self.sessions.lock().get_mut(id) {
                    a.selection.mode = Some(mode.clone());
                }
                self.client
                    .call(
                        "session.switchAgent",
                        Req::new()
                            .path("sessionID", id)
                            .body(json!({"agent": mode})),
                    )
                    .await
                    .map_err(classify)?;
            }
        }
        Ok(())
    }

    pub(super) async fn current_options(&self, id: &str) -> R<Value> {
        let (cwd, sel) = self.selection(id)?;
        Ok(config_options(&self.catalog(&cwd).await?, &sel))
    }

    pub(super) async fn cancel_turn(&self, id: &str, wait: bool) -> bool {
        let ctl = self.turns.lock().get(id).cloned();
        let Some(ctl) = ctl else { return false };
        let _ = ctl.cancel.send(true);
        if wait {
            let mut done = ctl.done.clone();
            while !*done.borrow() {
                if done.changed().await.is_err() {
                    break;
                }
            }
        }
        true
    }

    // -----------------------------------------------------------------------------------------
    // methods

    pub(super) async fn handle(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        request_id: &Value,
    ) -> R<Value> {
        match method {
            "initialize" => self.initialize(&params),
            "authenticate" => Self::authenticate(&params),
            "session/new" => self.session_new(&params, request_id).await,
            "session/load" | "session/resume" => {
                self.session_load(method, &params, request_id).await
            }
            "session/fork" => self.session_fork(&params, request_id).await,
            "session/list" => self.session_list(&params).await,
            "session/delete" => self.session_delete(&params).await,
            "session/close" => self.session_close(&params).await,
            "session/set_config_option" => {
                let id = s(&params, "sessionId").to_string();
                self.selection(&id)?;
                let config = s(&params, "configId").to_string();
                let Some(value) = params.get("value").and_then(Value::as_str) else {
                    return Err(AcpError::invalid_config(&config));
                };
                self.select(&id, &config, value).await?;
                Ok(json!({"configOptions": self.current_options(&id).await?}))
            }
            "session/set_mode" => {
                let id = s(&params, "sessionId").to_string();
                self.selection(&id)?;
                self.select(&id, "mode", s(&params, "modeId")).await?;
                Ok(json!({}))
            }
            "session/prompt" => self.session_prompt(&params, request_id).await,
            // Interim extension until ACP has native mid-turn steering.
            "_session/steering" => {
                let (id, blocks) = parse_steering(&params)?;
                self.steer(&id, blocks).await
            }
            other => Err(AcpError::method_not_found(other)),
        }
    }
}

mod session;

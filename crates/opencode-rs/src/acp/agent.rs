//! ACP session agent state and request orchestration.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::content::prepare;
use super::protocol::{
    Attached, Catalog, Change, R, Selection, available_commands, classify, config_options,
    directory_rules, find_model, fs_resolve, listed_directories, parse_caps, parse_cwd,
    parse_directories, resolve_change, s, variant_ids,
};
use super::turn::parse_steering;
use super::{AFTER, AUTH_METHOD_ID, AcpError, Agent, DIRECTORIES_KEY, replay_message};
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

    pub(super) async fn register_mcp(&self, id: &str, cwd: &str, servers: &[Value]) -> R<()> {
        for server in servers {
            let name = s(server, "name").to_string();
            let pairs = |k: &str, kk: &str| -> Map<String, Value> {
                server
                    .get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|e| {
                                (
                                    s(e, "name").to_string(),
                                    e.get(kk).cloned().unwrap_or(Value::Null),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let config = if server.get("type").is_some() {
                json!({"type": "remote", "url": server.get("url"), "headers": pairs("headers", "value"), "oauth": false})
            } else {
                let mut cmd = vec![server.get("command").cloned().unwrap_or(Value::Null)];
                cmd.extend(
                    server
                        .get("args")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default(),
                );
                json!({"type": "local", "command": cmd, "environment": pairs("env", "value")})
            };
            if self.mcp.lock().get(id).and_then(|m| m.get(&name)) == Some(&config) {
                continue;
            }
            self.mcp
                .lock()
                .entry(id.to_string())
                .or_default()
                .insert(name.clone(), config.clone());
            if let Err(e) = self
                .client
                .call(
                    "experimental.mcp.add",
                    Req::new()
                        .path("server", &name)
                        .location(cwd)
                        .body(json!({"config": config})),
                )
                .await
            {
                if let Some(m) = self.mcp.lock().get_mut(id) {
                    m.remove(&name);
                }
                return Err(classify(e));
            }
        }
        Ok(())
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
            "initialize" => {
                let caps = params.get("clientCapabilities");
                *self.caps.lock() = parse_caps(caps);
                let mut auth = json!({"description": "Run `opencode-rs auth login` in the terminal", "name": "Login with opencode-rs", "id": AUTH_METHOD_ID});
                if caps
                    .and_then(|c| c.pointer("/auth/terminal"))
                    .is_some_and(|t| t.as_bool().unwrap_or(!t.is_null()))
                {
                    auth["type"] = json!("terminal");
                    auth["args"] = json!(["--login"]);
                }
                if caps.and_then(|c| c.pointer("/_meta/terminal-auth")) == Some(&Value::Bool(true))
                {
                    auth["_meta"] = json!({"terminal-auth": {"command": crate::cli::spec::CLI_NAME, "args": ["auth", "login"], "label": "OpenCode Login"}});
                }
                Ok(json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "mcpCapabilities": {"http": true, "sse": false},
                        "promptCapabilities": {"embeddedContext": true, "image": true},
                        "sessionCapabilities": {"additionalDirectories": {}, "close": {}, "delete": {}, "fork": {}, "list": {}, "resume": {}},
                        "_meta": {"opencode/child-session-updates": true},
                    },
                    "authMethods": [auth],
                    "_meta": {"steering": {"supported": true}},
                    "agentInfo": {"name": "OpenCode", "version": oc_util::version::VERSION},
                }))
            }
            "authenticate" => {
                let m = s(&params, "methodId");
                if m != AUTH_METHOD_ID {
                    return Err(AcpError::invalid_params(
                        format!("unknown auth method: {m}"),
                        json!({"methodId": m}),
                    ));
                }
                Ok(json!({}))
            }
            "session/new" => {
                let (cwd, dirs) = parse_directories(
                    params.get("cwd").unwrap_or(&Value::Null),
                    params.get("additionalDirectories"),
                )?;
                let servers = Self::check_mcp(params.get("mcpServers"))?;
                self.catalog(&cwd).await?;
                let mut body = json!({"location": {"directory": cwd}});
                if !dirs.is_empty() {
                    body["permissions"] = Value::Array(directory_rules(&dirs));
                    body["metadata"] = json!({DIRECTORIES_KEY: dirs});
                }
                let created = self
                    .client
                    .call("session.create", Req::new().body(body))
                    .await
                    .map_err(classify)?
                    .get("data")
                    .cloned()
                    .unwrap_or(Value::Null);
                let (id, options, catalog) = self.attach(&created, &cwd, &servers).await?;
                self.unprompted.lock().insert(id.clone());
                self.pending_after(request_id, id.clone(), catalog);
                Ok(json!({"sessionId": id, "configOptions": options}))
            }
            "session/load" | "session/resume" => {
                let (cwd, dirs) = parse_directories(
                    params.get("cwd").unwrap_or(&Value::Null),
                    params.get("additionalDirectories"),
                )?;
                let servers = Self::check_mcp(params.get("mcpServers"))?;
                let session = self.get_session(s(&params, "sessionId"), &cwd).await?;
                self.activate(&session, &dirs).await?;
                let dir =
                    s(session.get("location").unwrap_or(&Value::Null), "directory").to_string();
                let (id, options, catalog) = self.attach(&session, &dir, &servers).await?;
                if method == "session/load" {
                    if let Err(e) = self.replay(&id, &dir).await {
                        self.detach(&id);
                        return Err(e);
                    }
                    self.pending_after(request_id, id.clone(), catalog);
                    return Ok(
                        json!({"configOptions": self.current_options(&id).await.unwrap_or(options)}),
                    );
                }
                self.pending_after(request_id, id, catalog);
                Ok(json!({"configOptions": options}))
            }
            "session/fork" => {
                let (cwd, dirs) = parse_directories(
                    params.get("cwd").unwrap_or(&Value::Null),
                    params.get("additionalDirectories"),
                )?;
                let servers = Self::check_mcp(params.get("mcpServers"))?;
                let session = self.get_session(s(&params, "sessionId"), &cwd).await?;
                let forked = self
                    .client
                    .call(
                        "session.fork",
                        Req::new()
                            .path("sessionID", s(&session, "id"))
                            .body(json!({})),
                    )
                    .await
                    .map_err(classify)?
                    .get("data")
                    .cloned()
                    .unwrap_or(Value::Null);
                self.activate(&forked, &dirs).await?;
                let dir =
                    s(forked.get("location").unwrap_or(&Value::Null), "directory").to_string();
                let (id, options, catalog) = self.attach(&forked, &dir, &servers).await?;
                self.pending_after(request_id, id.clone(), catalog);
                Ok(json!({"sessionId": id, "configOptions": options}))
            }
            "session/list" => {
                let mut req = Req::new();
                if let Some(cwd) = params.get("cwd").filter(|c| !c.is_null()) {
                    req = req.query("directory", json!(parse_cwd(cwd)?));
                }
                req = req.query("order", json!("desc")).query("limit", json!(100));
                if let Some(c) = params
                    .get("cursor")
                    .and_then(Value::as_str)
                    .filter(|c| !c.is_empty())
                {
                    req = req.query("cursor", json!(c));
                }
                let page = self
                    .client
                    .call("session.list", req)
                    .await
                    .map_err(classify)?;
                let iso = |ms: i64| {
                    chrono::DateTime::from_timestamp_millis(ms)
                        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
                        .unwrap_or_default()
                };
                let sessions: Vec<Value> = page
                    .get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|session| {
                        let mut o = Map::new();
                        o.insert("sessionId".into(), session["id"].clone());
                        o.insert(
                            "cwd".into(),
                            session
                                .pointer("/location/directory")
                                .cloned()
                                .unwrap_or(Value::Null),
                        );
                        let dirs = listed_directories(session);
                        if !dirs.is_empty() {
                            o.insert("additionalDirectories".into(), json!(dirs));
                        }
                        let title = session
                            .get("title")
                            .and_then(Value::as_str)
                            .map(String::from)
                            .unwrap_or_else(|| {
                                format!(
                                    "{} session - {}",
                                    if session.get("parentID").is_some_and(|p| !p.is_null()) {
                                        "Child"
                                    } else {
                                        "New"
                                    },
                                    iso(session
                                        .pointer("/time/created")
                                        .and_then(Value::as_i64)
                                        .unwrap_or(0))
                                )
                            });
                        o.insert("title".into(), json!(title));
                        o.insert(
                            "updatedAt".into(),
                            json!(iso(session
                                .pointer("/time/updated")
                                .and_then(Value::as_i64)
                                .unwrap_or(0))),
                        );
                        Value::Object(o)
                    })
                    .collect();
                let mut out = json!({"sessions": sessions});
                if let Some(n) = page.pointer("/cursor/next").and_then(Value::as_str) {
                    out["nextCursor"] = json!(n);
                }
                Ok(out)
            }
            "session/delete" => {
                let id = s(&params, "sessionId").to_string();
                self.unprompted.lock().remove(&id);
                self.cancel_turn(&id, true).await;
                if id.starts_with("ses") {
                    match self
                        .client
                        .call("session.remove", Req::new().path("sessionID", &id))
                        .await
                    {
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.tag(),
                                Some("SessionNotFoundError") | Some("InvalidRequestError")
                            ) => {}
                        Err(e) => return Err(classify(e)),
                    }
                }
                self.detach(&id);
                Ok(json!({}))
            }
            "session/close" => {
                let id = s(&params, "sessionId").to_string();
                if !self.cancel_turn(&id, true).await && id.starts_with("ses") {
                    match self
                        .client
                        .call("session.interrupt", Req::new().path("sessionID", &id))
                        .await
                    {
                        Ok(_) => {}
                        Err(e)
                            if matches!(
                                e.tag(),
                                Some("SessionNotFoundError") | Some("InvalidRequestError")
                            ) => {}
                        Err(e) => return Err(classify(e)),
                    }
                }
                self.detach(&id);
                self.discard_unprompted(&id).await;
                Ok(json!({}))
            }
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
            "session/prompt" => {
                let id = s(&params, "sessionId").to_string();
                self.unprompted.lock().remove(&id);
                self.prompt_requests
                    .lock()
                    .insert(request_id.to_string(), id.clone());
                let (responded_tx, responded) = watch::channel(false);
                self.responded
                    .lock()
                    .insert(request_id.to_string(), responded_tx);
                let r = self
                    .clone()
                    .prompt(
                        &id,
                        params
                            .get("prompt")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default(),
                        responded,
                    )
                    .await;
                self.prompt_requests.lock().remove(&request_id.to_string());
                r
            }
            // Interim extension until ACP has native mid-turn steering.
            "_session/steering" => {
                let (id, blocks) = parse_steering(&params)?;
                self.steer(&id, blocks).await
            }
            other => Err(AcpError::method_not_found(other)),
        }
    }

    /// `discardUnprompted`: a session `session/new` created and nobody prompted is removed on close, unless another
    /// client of the same server used it.
    pub(super) async fn discard_unprompted(&self, id: &str) {
        if !self.unprompted.lock().remove(id) {
            return;
        }
        let result: Result<(), String> = async {
            if !id.starts_with("ses") {
                return Err(format!("Invalid session ID: {id}"));
            }
            let messages = self
                .client
                .call(
                    "session.message.list",
                    Req::new().path("sessionID", id).query("limit", json!(1)),
                )
                .await
                .map_err(|e| e.to_string())?;
            if messages
                .get("data")
                .and_then(Value::as_array)
                .is_none_or(|a| a.is_empty())
            {
                self.client
                    .call("session.remove", Req::new().path("sessionID", id))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "ACP could not remove an unused session");
        }
    }

    /// `turn.steer`: redirects a running turn; an idle session is left alone so a steer never starts a turn.
    pub(super) async fn steer(&self, id: &str, blocks: Vec<Value>) -> R<Value> {
        let (cwd, _) = self.selection(id)?;
        let active = self
            .client
            .call("session.active", Req::new())
            .await
            .map_err(classify)?;
        if !active
            .get("data")
            .and_then(Value::as_object)
            .is_some_and(|o| o.contains_key(id))
        {
            return Ok(json!({"outcome": "promptRequired", "reason": "noRunningTurn"}));
        }
        let catalog = self.catalog(&cwd).await?;
        let prepared = prepare(&catalog, &blocks)?;
        let c = &self.client;
        if !prepared.synthetic.is_empty() {
            c.call("session.synthetic", Req::new().path("sessionID", id).body(json!({"text": prepared.synthetic.join("\n\n"), "description": "ACP embedded context", "delivery": "steer", "resume": false})))
                .await
                .map_err(classify)?;
        }
        // Without resume, a session that went idle after the check keeps the steer queued instead of starting a turn.
        c.call(
            "session.prompt",
            Req::new()
                .path("sessionID", id)
                .body(json!({"id": prepared.start_id, "text": prepared.text, "files": prepared.files, "delivery": "steer", "resume": false})),
        )
        .await
        .map_err(classify)?;
        Ok(json!({"outcome": "injected"}))
    }

    /// Updates sent after the response of new/load/resume/fork has been written.
    pub(super) fn pending_after(&self, request_id: &Value, id: String, catalog: Catalog) {
        AFTER.lock().insert(request_id.to_string(), (id, catalog));
    }

    pub(super) async fn replay(&self, id: &str, cwd: &str) -> R<()> {
        let caps = *self.caps.lock();
        let mut cursor: Option<String> = None;
        loop {
            let mut req = Req::new().path("sessionID", id).query("limit", json!(200));
            req = match &cursor {
                Some(c) => req.query("cursor", json!(c)),
                None => req.query("order", json!("asc")),
            };
            let page = self
                .client
                .call("session.message.list", req)
                .await
                .map_err(classify)?;
            for m in page
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                for update in replay_message(&m, cwd, caps) {
                    self.conn.update(id, update);
                }
            }
            match page.pointer("/cursor/next").and_then(Value::as_str) {
                Some(n) => cursor = Some(n.into()),
                None => return Ok(()),
            }
        }
    }
}

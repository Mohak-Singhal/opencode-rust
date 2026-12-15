//! ACP session lifecycle methods (split from `agent` for size):
//! initialize/authenticate and session new/load/fork/list/delete/close/prompt.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::super::Agent;
use super::super::content::prepare;
use super::super::protocol::{
    Catalog, R, classify, directory_rules, listed_directories, parse_caps, parse_cwd,
    parse_directories, s,
};
use super::super::{AFTER, AUTH_METHOD_ID, AcpError, DIRECTORIES_KEY, replay_message};
use crate::client::Req;

impl Agent {
    pub(super) fn initialize(&self, params: &Value) -> R<Value> {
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
        if caps.and_then(|c| c.pointer("/_meta/terminal-auth")) == Some(&Value::Bool(true)) {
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

    pub(super) fn authenticate(params: &Value) -> R<Value> {
        let m = s(params, "methodId");
        if m != AUTH_METHOD_ID {
            return Err(AcpError::invalid_params(
                format!("unknown auth method: {m}"),
                json!({"methodId": m}),
            ));
        }
        Ok(json!({}))
    }

    pub(super) async fn session_new(&self, params: &Value, request_id: &Value) -> R<Value> {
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

    pub(super) async fn session_load(
        &self,
        method: &str,
        params: &Value,
        request_id: &Value,
    ) -> R<Value> {
        let (cwd, dirs) = parse_directories(
            params.get("cwd").unwrap_or(&Value::Null),
            params.get("additionalDirectories"),
        )?;
        let servers = Self::check_mcp(params.get("mcpServers"))?;
        let session = self.get_session(s(params, "sessionId"), &cwd).await?;
        self.activate(&session, &dirs).await?;
        let dir = s(session.get("location").unwrap_or(&Value::Null), "directory").to_string();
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

    pub(super) async fn session_fork(&self, params: &Value, request_id: &Value) -> R<Value> {
        let (cwd, dirs) = parse_directories(
            params.get("cwd").unwrap_or(&Value::Null),
            params.get("additionalDirectories"),
        )?;
        let servers = Self::check_mcp(params.get("mcpServers"))?;
        let session = self.get_session(s(params, "sessionId"), &cwd).await?;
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
        let dir = s(forked.get("location").unwrap_or(&Value::Null), "directory").to_string();
        let (id, options, catalog) = self.attach(&forked, &dir, &servers).await?;
        self.pending_after(request_id, id.clone(), catalog);
        Ok(json!({"sessionId": id, "configOptions": options}))
    }

    pub(super) async fn session_list(&self, params: &Value) -> R<Value> {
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

    pub(super) async fn session_delete(&self, params: &Value) -> R<Value> {
        let id = s(params, "sessionId").to_string();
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

    pub(super) async fn session_close(&self, params: &Value) -> R<Value> {
        let id = s(params, "sessionId").to_string();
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

    pub(super) async fn session_prompt(
        self: &Arc<Self>,
        params: &Value,
        request_id: &Value,
    ) -> R<Value> {
        let id = s(params, "sessionId").to_string();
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

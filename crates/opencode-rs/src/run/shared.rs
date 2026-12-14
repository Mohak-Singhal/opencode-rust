//! Shared run state, event coordination, and lifecycle management.

use super::*;

impl Shared {
    pub(super) fn emit(&self, ty: &str, timestamp: i64, data: Vec<(&str, Value)>) -> bool {
        if self.p.format != Format::Json {
            return false;
        }
        let mut o = Map::new();
        o.insert("type".into(), json!(ty));
        o.insert("timestamp".into(), json!(timestamp));
        o.insert("sessionID".into(), json!(self.p.session_id));
        for (k, v) in data {
            o.insert(k.into(), v);
        }
        write_stdout(&format!("{}{EOL}", Value::Object(o)));
        true
    }

    pub(super) fn block(line: &str) {
        ui::empty();
        ui::println(&[line]);
        ui::empty();
    }

    // ---- ownership, permissions and forms ---------------------------------------------------------------

    /// `ownsSession`: this run's session and its descendants (subagents' asks belong to the run too).
    pub(super) async fn owns(&self, session_id: &str) -> bool {
        let mut chain = vec![];
        let mut current = session_id.to_string();
        let result = loop {
            if current == self.p.session_id {
                break true;
            }
            if let Some(v) = self.state.lock().owned.get(&current).copied() {
                break v;
            }
            chain.push(current.clone());
            match self
                .p
                .client
                .call("session.get", Req::new().path("sessionID", &current))
                .await
            {
                Ok(v) => match v.pointer("/data/parentID").and_then(Value::as_str) {
                    Some(parent) => current = parent.to_string(),
                    None => break false,
                },
                Err(_) => break false,
            }
        };
        let mut st = self.state.lock();
        for c in chain {
            st.owned.insert(c, result);
        }
        result
    }

    /// `ownsForm`: MCP elicitations belong to the "global" sentinel rather than a session; on a shared server they
    /// may belong to another client.
    pub(super) async fn owns_form(&self, form: &Value, location: Option<&Value>) -> bool {
        let session = form.get("sessionID").and_then(Value::as_str).unwrap_or("");
        if session == GLOBAL_FORM_SESSION_ID {
            return self.p.standalone
                && location
                    .and_then(|l| l.get("directory"))
                    .and_then(Value::as_str)
                    == Some(self.p.directory.as_str());
        }
        self.owns(session).await
    }

    pub(super) async fn reply_permission(&self, request: &Value) {
        let action = request.get("action").and_then(Value::as_str).unwrap_or("");
        let resources: Vec<&str> = request
            .get("resources")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if !self.p.auto {
            ui::println(&[
                &format!("{}!", ui::TEXT_WARNING_BOLD),
                &format!(
                    "{}permission requested: {action} ({}); auto-rejecting",
                    ui::TEXT_NORMAL,
                    resources.join(", ")
                ),
            ]);
        }
        let body = if self.p.auto {
            json!({"decision": "once"})
        } else {
            json!({"decision": "reject", "message": PERMISSION_REJECTED_FEEDBACK})
        };
        let _ = self
            .p
            .client
            .call(
                "session.permission.reply",
                Req::new()
                    .path(
                        "sessionID",
                        request
                            .get("sessionID")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    )
                    .path(
                        "requestID",
                        request.get("id").and_then(Value::as_str).unwrap_or(""),
                    )
                    .body(body),
            )
            .await;
    }

    /// `cancelForm`: a cancelled question lets the model continue; any other input request fails the run.
    pub(super) async fn cancel_form(&self, form: &Value) -> Result<(), String> {
        let question = form.pointer("/metadata/kind").and_then(Value::as_str) == Some("question");
        let session = form.get("sessionID").and_then(Value::as_str).unwrap_or("");
        let mut req = Req::new().path("sessionID", session).path(
            "formID",
            form.get("id").and_then(Value::as_str).unwrap_or(""),
        );
        if question {
            req = req.query("message", json!(QUESTION_CANCELLED_FEEDBACK));
        }
        // A global form is found through its location.
        if session == GLOBAL_FORM_SESSION_ID {
            req = req.header(
                "x-opencode-directory",
                crate::client::encode_component(&self.p.directory),
            );
        }
        if let Err(e) = self.p.client.call("session.form.cancel", req).await
            && e.tag() != Some("FormAlreadySettledError")
        {
            return Err(e.to_string());
        }
        if !question {
            let title = match form.get("title") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
                None => "undefined".into(),
            };
            let mut st = self.state.lock();
            if st.failure.is_none() {
                st.failure = Some(
                    json!({"type": "unknown", "message": format!("Cancelled a request for input this run cannot answer: {title}")}),
                );
            }
        }
        Ok(())
    }

    // ---- the event consumer ------------------------------------------------------------------------------

    pub(super) fn bump(&self) {
        self.ended.send_modify(|e| e.generation += 1);
    }

    /// A task stopped once the run is over (see `tasks`).
    pub(super) fn track<T: Send + 'static>(&self, task: tokio::task::JoinHandle<T>) {
        self.tasks
            .lock()
            .push((task.abort_handle(), task.map(|_| ()).boxed()));
    }

    /// `controller.abort()`: stop reading events, and drop whatever request a cancelled lifecycle still has open.
    pub(super) async fn stop_tasks(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let tasks = std::mem::take(&mut *self.tasks.lock());
        for (abort, _) in &tasks {
            abort.abort();
        }
        // The aborted tasks have dropped their connections once they are joined.
        futures::future::join_all(tasks.into_iter().map(|(_, joined)| joined)).await;
    }

    /// Wait until the deferred captured at `generation` settles.
    pub(super) async fn ended(&self, generation: u64) -> Result<(), String> {
        let mut rx = self.ended.subscribe();
        loop {
            {
                let e = rx.borrow_and_update();
                if e.generation > generation {
                    return Ok(());
                }
                if let Some(err) = &e.error {
                    return Err(err.clone());
                }
            }
            if rx.changed().await.is_err() {
                return std::future::pending().await;
            }
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.ended.borrow().generation
    }

    pub(super) async fn consume(self: Arc<Self>, mut stream: EventStream) -> Result<(), String> {
        loop {
            let event = match stream.next().await {
                Some(Ok(e)) => e,
                Some(Err(e)) => {
                    if self.closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    return Err(e.to_string());
                }
                None => {
                    if self.closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    return Err("Event stream disconnected during prompt execution".into());
                }
            };
            let ty = event
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            if ty == "permission.asked" {
                if self
                    .owns(data.get("sessionID").and_then(Value::as_str).unwrap_or(""))
                    .await
                {
                    self.reply_permission(&data).await;
                }
                continue;
            }
            if ty == "form.created" {
                let form = data.get("form").cloned().unwrap_or(Value::Null);
                if self.owns_form(&form, event.get("location")).await {
                    self.cancel_form(&form).await?;
                }
                continue;
            }
            let Some(session_id) = data.get("sessionID") else {
                continue;
            };
            let session_id = session_id.as_str().unwrap_or("").to_string();
            let terminal = terminal_outcome(&event);
            let (jobs, phase) = {
                let st = self.state.lock();
                (st.job_sessions.contains(&session_id), st.phase)
            };
            if jobs {
                // Upstream interrupts on `session.execution.started`. An interrupt that lands before the wake has
                // delivered the notice that rang it claims that wake and parks the notice in the inbox with nothing
                // left to deliver it, so the cancel would wait for an end that never comes (until the shutdown
                // deadline). On upstream's single-threaded server the interrupt rarely gets in before delivery; here
                // the request is handled in parallel with the wake and often does, so the execution is interrupted
                // once it delivered its input or started a step, and input queued meanwhile is resumed (see
                // `interrupt`).
                if phase == Phase::Cancelling
                    && (ty == "session.inbox.delivered" || ty == "session.step.started")
                {
                    tokio::spawn(interrupt(self.p.client.clone(), session_id.clone()));
                }
                if terminal.is_some() {
                    self.bump();
                }
            }
            if session_id != self.p.session_id {
                continue;
            }
            let render = {
                let mut st = self.state.lock();
                if ty == "session.inbox.delivered"
                    && data.get("inboxID").and_then(Value::as_str) == Some(self.message_id.as_str())
                {
                    st.promoted = true;
                }
                // A busy period that ends before this prompt is delivered leaves the prompt queued for good.
                if let Some(t) = &terminal {
                    if !st.promoted && t.error.is_some() && st.failure.is_none() {
                        st.failure = t.error.clone();
                    }
                    if st.promoted {
                        st.outcomes.push(t.clone());
                    }
                }
                st.promoted && st.phase == Phase::Running
            };
            if render {
                self.event(&event).await;
            }
        }
    }

    // ---- background jobs ---------------------------------------------------------------------------------

    /// The jobs this prompt started (older ones belong to someone else), or `[]` while one of their wakes is
    /// queued or running; `None` once nothing is left. Work moves job → inbox → active, so reading in that order
    /// can't miss it.
    pub(super) async fn background(&self) -> Result<Option<Vec<Value>>, String> {
        let admission = self.admission.lock().clone();
        let Some(admission) = admission else {
            return Ok(None);
        };
        let admitted = admission.await?;
        let Some(since) = admitted.pointer("/time/created").and_then(Value::as_f64) else {
            return Ok(None);
        };
        let client = &self.p.client;
        let jobs = match client
            .call(
                "experimental.job.list",
                Req::new()
                    .query("sessionID", json!(self.p.session_id))
                    .query("descendants", json!(true)),
            )
            .await
        {
            Ok(v) => v
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            // Servers older than the job list endpoint answer 404 with no JSON body; they have no jobs to report.
            Err(ClientError::Client {
                reason: "UnsupportedContentType",
                ..
            }) => vec![],
            Err(ClientError::Client {
                reason: "UnexpectedStatus",
                status: Some(404),
                ..
            }) => vec![],
            Err(e) => return Err(e.to_string()),
        };
        let running: Vec<Value> = jobs
            .into_iter()
            .filter(|j| {
                j.pointer("/time/started")
                    .and_then(Value::as_f64)
                    .is_some_and(|t| t >= since)
            })
            .collect();
        let sessions = {
            let mut st = self.state.lock();
            for job in &running {
                if let Some(s) = job.get("sessionID").and_then(Value::as_str) {
                    st.job_sessions.insert(s.to_string());
                }
                if job.get("kind").and_then(Value::as_str) == Some("subagent")
                    && let Some(s) = job.get("childSessionID").and_then(Value::as_str)
                {
                    st.job_sessions.insert(s.to_string());
                }
            }
            st.job_sessions.iter().cloned().collect::<Vec<_>>()
        };
        if !running.is_empty() {
            return Ok(Some(running));
        }
        let inboxes = futures::future::join_all(
            sessions
                .iter()
                .map(|sid| client.call("session.inbox.list", Req::new().path("sessionID", sid))),
        )
        .await;
        let mut busy = false;
        for inbox in inboxes {
            let inbox = inbox.map_err(|e| e.to_string())?;
            busy |= inbox
                .get("data")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
        }
        if busy {
            return Ok(Some(running));
        }
        let active = client
            .call("session.active", Req::new())
            .await
            .map_err(|e| e.to_string())?;
        for sid in active
            .get("data")
            .and_then(Value::as_object)
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            if self.owns(&sid).await {
                return Ok(Some(running));
            }
        }
        Ok(None)
    }

    pub(super) async fn projected(&self) -> Result<(bool, Vec<Value>), String> {
        let mut messages = vec![];
        let mut cursor: Option<String> = None;
        loop {
            let mut req = Req::new()
                .path("sessionID", &self.p.session_id)
                .query("limit", json!(200));
            req = match &cursor {
                Some(c) => req.query("cursor", json!(c)),
                None => req.query("order", json!("desc")),
            };
            let page = self
                .p
                .client
                .call("session.message.list", req)
                .await
                .map_err(|e| e.to_string())?;
            for m in page
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                if m.get("id").and_then(Value::as_str) == Some(self.message_id.as_str()) {
                    messages.reverse();
                    return Ok((true, messages));
                }
                messages.push(m);
            }
            match page.pointer("/cursor/next").and_then(Value::as_str) {
                Some(n) => cursor = Some(n.to_string()),
                None => return Ok((false, vec![])),
            }
        }
    }

    // ---- the lifecycle -----------------------------------------------------------------------------------

    /// admitting → running → settling → waiting for this prompt's jobs. `None` when the run was stopped first.
    pub(super) async fn lifecycle(
        self: Arc<Self>,
        stream: EventStream,
    ) -> Result<Option<Projected>, String> {
        let client = self.p.client.clone();
        let sid = self.p.session_id.clone();
        if let Some(agent) = &self.p.agent {
            client
                .call(
                    "session.switchAgent",
                    Req::new()
                        .path("sessionID", &sid)
                        .body(json!({"agent": agent})),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(model) = &self.p.model {
            client
                .call(
                    "session.switchModel",
                    Req::new()
                        .path("sessionID", &sid)
                        .body(json!({"model": model})),
                )
                .await
                .map_err(|e| e.to_string())?;
        }
        if crate::signals::received().is_some() {
            return Ok(None);
        }
        // A failed stream rejects whatever wait is pending, since no further end could be seen.
        {
            let me = self.clone();
            self.track(tokio::spawn(async move {
                if let Err(e) = me.clone().consume(stream).await {
                    me.ended.send_modify(|s| s.error = Some(e));
                }
            }));
        }
        let body = json!({"id": self.message_id, "text": self.p.message, "files": self.p.files, "delivery": "steer"});
        let admission: Admission = {
            let client = client.clone();
            let sid = sid.clone();
            async move {
                client
                    .call(
                        "session.prompt",
                        Req::new().path("sessionID", &sid).body(body),
                    )
                    .await
                    .map(|v| v.get("data").cloned().unwrap_or(Value::Null))
                    .map_err(|e| e.to_string())
            }
            .boxed()
            .shared()
        };
        *self.admission.lock() = Some(admission.clone());
        admission.await?;
        let (permissions, forms, globals) = tokio::join!(
            client.call(
                "session.permission.list",
                Req::new().path("sessionID", &sid)
            ),
            client.call("session.form.list", Req::new().path("sessionID", &sid)),
            async {
                if self.p.standalone {
                    client
                        .call("form.list", Req::new().location(&self.p.directory))
                        .await
                        .ok()
                } else {
                    None
                }
            },
        );
        let list = |v: Result<Value, ClientError>| {
            v.ok()
                .and_then(|v| v.get("data").and_then(Value::as_array).cloned())
                .unwrap_or_default()
        };
        let mut cancels = list(forms);
        if let Some(globals) = &globals {
            let location = globals.get("location");
            for form in globals
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                // Only the global forms of this run's location (`ownsForm(...) === true`).
                if form.get("sessionID").and_then(Value::as_str) == Some(GLOBAL_FORM_SESSION_ID)
                    && self.owns_form(&form, location).await
                {
                    cancels.push(form);
                }
            }
        }
        let permissions = list(permissions);
        let (_, cancelled) = tokio::join!(
            futures::future::join_all(permissions.iter().map(|p| self.reply_permission(p))),
            futures::future::join_all(cancels.iter().map(|f| self.cancel_form(f))),
        );
        cancelled.into_iter().collect::<Result<Vec<_>, _>>()?;

        let mut waited = false;
        let mut shown = 0usize;
        loop {
            let generation = self.generation();
            client
                .call(
                    "experimental.session.wait",
                    Req::new().path("sessionID", &sid),
                )
                .await
                .map_err(|e| e.to_string())?;
            if crate::signals::received().is_some() {
                return Ok(None);
            }
            let (found, messages) = self.projected().await?;
            let (failure, outcomes) = {
                let st = self.state.lock();
                (st.failure.is_some(), !st.outcomes.is_empty())
            };
            if failure
                || outcomes
                || messages
                    .iter()
                    .any(|m| m.get("type").and_then(Value::as_str) == Some("idle"))
            {
                let pending = if failure {
                    None
                } else {
                    self.background().await?
                };
                let Some(pending) = pending else {
                    return Ok(Some(Projected {
                        found,
                        messages,
                        background: waited,
                    }));
                };
                if !pending.is_empty() && pending.len() != shown {
                    self.waiting(&pending);
                }
                if !pending.is_empty() {
                    shown = pending.len();
                }
                waited = true;
            }
            self.ended(generation).await?;
        }
    }

    /// cancelling: a wake can still start after the interrupt (the notice each cancelled job queues), so the
    /// consumer interrupts every execution that delivers input until the tree is quiet.
    pub(super) async fn cancel(&self) -> Result<(), String> {
        self.state.lock().phase = Phase::Cancelling;
        let admission = self.admission.lock().clone();
        let Some(admission) = admission else {
            return Ok(());
        };
        if admission.await.is_err() {
            return Ok(());
        }
        let client = &self.p.client;
        let sid = &self.p.session_id;
        if !self.state.lock().promoted {
            let _ = client
                .call(
                    "session.inbox.cancel",
                    Req::new()
                        .path("sessionID", sid)
                        .path("inboxID", &self.message_id),
                )
                .await;
        }
        let running = self.background().await.ok().flatten().unwrap_or_default();
        let jobs = running.iter().map(|job| async move {
            match job.get("kind").and_then(Value::as_str) {
                Some("shell") => {
                    let id = job.get("shellID").and_then(Value::as_str).unwrap_or("");
                    let _ = client
                        .call(
                            "shell.remove",
                            Req::new().path("id", id).location(&self.p.directory),
                        )
                        .await;
                }
                Some("subagent") => {
                    let child = job
                        .get("childSessionID")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let _ = client
                        .call("session.interrupt", Req::new().path("sessionID", child))
                        .await;
                }
                _ => {}
            }
        });
        tokio::join!(
            interrupt(client.clone(), sid.clone()),
            futures::future::join_all(jobs)
        );
        loop {
            let generation = self.generation();
            client
                .call(
                    "experimental.session.wait",
                    Req::new().path("sessionID", sid),
                )
                .await
                .map_err(|e| e.to_string())?;
            let pending = self.background().await?;
            match pending {
                None => return Ok(()),
                Some(p) if only_uncancellable(&p) => return Ok(()),
                _ => {}
            }
            self.ended(generation).await?;
        }
    }

    // ---- the renderer ------------------------------------------------------------------------------------

    pub(super) fn error(&self, error: &Value) {
        if !self.emit(
            "error",
            chrono::Utc::now().timestamp_millis(),
            vec![("error", error.clone())],
        ) {
            ui::error(error.get("message").and_then(Value::as_str).unwrap_or(""));
        }
    }

    pub(super) fn waiting(&self, jobs: &[Value]) {
        let list: Vec<Value> = jobs
            .iter()
            .map(|j| {
                let mut o = Map::new();
                o.insert("id".into(), j.get("id").cloned().unwrap_or(Value::Null));
                o.insert("kind".into(), j.get("kind").cloned().unwrap_or(Value::Null));
                put(&mut o, "title", j.get("title"));
                Value::Object(o)
            })
            .collect();
        if self.emit(
            "background_wait",
            chrono::Utc::now().timestamp_millis(),
            vec![("jobs", Value::Array(list))],
        ) {
            return;
        }
        ui::println(&[&format!(
            "{}waiting for {} background job{}{}",
            ui::TEXT_DIM,
            jobs.len(),
            if jobs.len() == 1 { "" } else { "s" },
            ui::TEXT_NORMAL
        )]);
    }

    /// `text(part, start, end)`: prints the part's text beyond what was printed for it, once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn text(
        &self,
        r: &mut Render,
        kind: &str,
        id: String,
        message_id: &str,
        ordinal: i64,
        text: &str,
        metadata: Option<&Value>,
        start: i64,
        end: i64,
    ) {
        if kind == "reasoning" && !self.p.thinking {
            return;
        }
        let k = key(kind, key(message_id, ordinal));
        let previous = r.printed.get(&k).cloned();
        if let Some(prev) = &previous
            && (prev == text || !text.starts_with(prev.as_str()))
        {
            return;
        }
        r.printed.insert(k, text.to_string());
        let value = &text[previous.as_deref().unwrap_or("").len()..];
        let mut part = Map::new();
        part.insert("id".into(), json!(id));
        part.insert("sessionID".into(), json!(self.p.session_id));
        part.insert("messageID".into(), json!(message_id));
        part.insert("type".into(), json!(kind));
        part.insert("text".into(), json!(value));
        if kind == "reasoning" {
            put(&mut part, "metadata", metadata);
        }
        part.insert("time".into(), json!({"start": start, "end": end}));
        if self.emit(kind, end, vec![("part", Value::Object(part))]) {
            return;
        }
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let line = if kind == "text" {
            trimmed.to_string()
        } else {
            format!("Thinking: {trimmed}")
        };
        if !crate::term::stdout_is_tty() {
            write_stdout(&format!("{line}{EOL}"));
            return;
        }
        Self::block(&if kind == "text" {
            line
        } else {
            format!("{}\x1b[3m{line}\x1b[0m{}", ui::TEXT_DIM, ui::TEXT_NORMAL)
        });
    }

    /// `tool(partID, messageID, item, metadata, timestamp)` for a completed or failed tool.
    pub(super) fn tool(
        &self,
        r: &mut Render,
        part_id: String,
        message_id: &str,
        item: &Value,
        metadata: Value,
        timestamp: i64,
    ) {
        let tid = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let k = key(message_id, &tid);
        if r.printed.contains_key(&k) {
            return;
        }
        r.printed.insert(k, String::new());
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        let state = item.get("state").cloned().unwrap_or(Value::Null);
        let start = item
            .pointer("/time/ran")
            .filter(|v| !v.is_null())
            .or_else(|| item.pointer("/time/created"))
            .cloned();
        let end = item
            .pointer("/time/completed")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or(json!(timestamp));
        let completed = state.get("status").and_then(Value::as_str) == Some("completed");
        let pstate = if completed {
            json!({"status": "completed", "input": state.get("input"), "output": tool_output_text(&name, state.get("content")), "title": name, "metadata": metadata, "time": {"start": start, "end": end}})
        } else {
            json!({"status": "error", "input": state.get("input"), "error": state.pointer("/error/message"), "metadata": metadata, "time": {"start": start, "end": end}})
        };
        let part = json!({"partID": part_id, "sessionID": self.p.session_id, "messageID": message_id, "type": "tool", "id": tid, "tool": name, "state": pstate});
        if self.emit("tool_use", timestamp, vec![("part", part)]) {
            return;
        }
        if completed {
            render_tool(item, &self.p.directory);
            return;
        }
        if state.get("content").is_some_and(|c| !c.is_null())
            && !tool_output_text(&name, state.get("content"))
                .trim()
                .is_empty()
        {
            let mut shown = item.clone();
            let mut s = Map::new();
            s.insert("status".into(), json!("completed"));
            put(&mut s, "input", state.get("input"));
            put(&mut s, "metadata", state.get("metadata"));
            put(&mut s, "content", state.get("content"));
            shown["state"] = Value::Object(s);
            render_tool(&shown, &self.p.directory);
        }
        render_tool_error(item, &self.p.directory);
        ui::error(
            state
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
    }

    pub(super) fn step(
        &self,
        r: &mut Render,
        start: bool,
        timestamp: i64,
        id: String,
        message_id: &str,
        rest: Vec<(&str, Option<&Value>)>,
    ) -> bool {
        r.steps.insert(message_id.to_string(), !start);
        let mut part = Map::new();
        part.insert("id".into(), json!(id));
        part.insert("sessionID".into(), json!(self.p.session_id));
        part.insert("messageID".into(), json!(message_id));
        part.insert(
            "type".into(),
            json!(if start { "step-start" } else { "step-finish" }),
        );
        for (k, v) in rest {
            put(&mut part, k, v);
        }
        self.emit(
            if start { "step_start" } else { "step_finish" },
            timestamp,
            vec![("part", Value::Object(part))],
        )
    }

    /// `render.event(event)`: a live event of this run's session while it runs.
    pub(super) async fn event(&self, event: &Value) {
        let mut r = self.render.lock().await;
        let r = &mut *r;
        let ty = event.get("type").and_then(Value::as_str).unwrap_or("");
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        let time = to_millis(event.get("created"));
        let event_id = event.get("id").and_then(Value::as_str).unwrap_or("");
        let amid = data
            .get("assistantMessageID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match ty {
            "session.retry.scheduled" => {
                let mut retry = Map::new();
                put(&mut retry, "messageID", data.get("assistantMessageID"));
                put(&mut retry, "attempt", data.get("attempt"));
                put(&mut retry, "nextRetryAt", data.get("at"));
                put(&mut retry, "error", data.get("error"));
                let fields: Vec<(&str, Value)> =
                    retry.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                if self.emit("retry", time, fields) {
                    return;
                }
                let attempt = match data.get("attempt") {
                    Some(Value::Number(n)) => n.to_string(),
                    Some(v) => v.to_string(),
                    None => "undefined".into(),
                };
                ui::println(&[
                    &format!("{}!", ui::TEXT_WARNING_BOLD),
                    &format!(
                        "{}retrying (attempt {attempt}): {}",
                        ui::TEXT_NORMAL,
                        data.pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("undefined")
                    ),
                ]);
            }
            // Each retried attempt of a step starts it again.
            "session.step.started" if !r.steps.contains_key(&amid) => {
                if !self.step(
                    r,
                    true,
                    time,
                    part_id(event_id),
                    &amid,
                    vec![("snapshot", data.get("snapshot"))],
                ) {
                    Self::block(&format!(
                        "> {} · {}",
                        data.get("agent").and_then(Value::as_str).unwrap_or(""),
                        data.pointer("/model/id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    ));
                }
            }
            "session.step.ended" => {
                self.step(
                    r,
                    false,
                    time,
                    part_id(event_id),
                    &amid,
                    vec![
                        ("reason", data.get("finish")),
                        ("snapshot", data.get("snapshot")),
                        ("cost", data.get("cost")),
                        ("tokens", data.get("tokens")),
                    ],
                );
            }
            "session.text.started" | "session.reasoning.started" => {
                let kind = if ty == "session.text.started" {
                    "text"
                } else {
                    "reasoning"
                };
                let ordinal = data.get("ordinal").cloned().unwrap_or(Value::Null);
                r.starts
                    .insert(key(kind, key(&amid, ordinal)), (part_id(event_id), time));
            }
            "session.text.ended" | "session.reasoning.ended" => {
                let kind = if ty == "session.text.ended" {
                    "text"
                } else {
                    "reasoning"
                };
                let ordinal = data.get("ordinal").cloned().unwrap_or(Value::Null);
                let started = r.starts.get(&key(kind, key(&amid, &ordinal))).cloned();
                let metadata = if kind == "reasoning" {
                    data.get("native").cloned()
                } else {
                    None
                };
                let text = data
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (id, start) = started.unwrap_or_else(|| (part_id(event_id), time));
                self.text(
                    r,
                    kind,
                    id,
                    &amid,
                    ordinal.as_i64().unwrap_or(0),
                    &text,
                    metadata.as_ref(),
                    start,
                    time,
                );
            }
            "session.tool.input.started" | "session.tool.called" => {
                let k = key(&amid, data.get("id").and_then(Value::as_str).unwrap_or(""));
                let current = r.tools.get(&k).cloned();
                let called = ty == "session.tool.called";
                let mut call = Map::new();
                put(&mut call, "executed", data.get("executed"));
                put(&mut call, "state", data.get("native"));
                r.tools.insert(
                    k,
                    ToolState {
                        id: current
                            .as_ref()
                            .map(|c| c.id.clone())
                            .unwrap_or_else(|| part_id(event_id)),
                        timestamp: current.as_ref().map(|c| c.timestamp).unwrap_or(time),
                        name: if called {
                            current
                                .as_ref()
                                .map(|c| c.name.clone())
                                .unwrap_or_else(|| "tool".into())
                        } else {
                            data.get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        },
                        input: if called {
                            data.get("input").cloned().unwrap_or(json!({}))
                        } else {
                            json!({})
                        },
                        raw: current.and_then(|c| c.raw),
                        call: called.then_some(Value::Object(call)),
                        metadata: json!({}),
                    },
                );
            }
            "session.tool.input.delta" | "session.tool.input.ended" | "session.tool.progress" => {
                let k = key(&amid, data.get("id").and_then(Value::as_str).unwrap_or(""));
                if let Some(t) = r.tools.get_mut(&k) {
                    match ty {
                        "session.tool.input.delta" => {
                            t.raw = Some(format!(
                                "{}{}",
                                t.raw.clone().unwrap_or_default(),
                                data.get("delta").and_then(Value::as_str).unwrap_or("")
                            ))
                        }
                        "session.tool.input.ended" => {
                            t.raw = data.get("text").and_then(Value::as_str).map(String::from)
                        }
                        _ => t.metadata = data.get("metadata").cloned().unwrap_or(Value::Null),
                    }
                }
            }
            "session.tool.success" | "session.tool.failed" => {
                let success = ty == "session.tool.success";
                let tid = data
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let current =
                    r.tools
                        .get(&key(&amid, &tid))
                        .cloned()
                        .unwrap_or_else(|| ToolState {
                            id: part_id(event_id),
                            timestamp: time,
                            name: "tool".into(),
                            input: json!({}),
                            metadata: json!({}),
                            ..Default::default()
                        });
                let mut result = Map::new();
                put(&mut result, "executed", data.get("executed"));
                put(&mut result, "state", data.get("native"));
                let native = match (
                    data.get("native").filter(|n| truthy(n)),
                    current.call.as_ref().and_then(|c| c.get("state")),
                ) {
                    (Some(n), Some(Value::Object(prev))) => {
                        let mut merged = prev.clone();
                        if let Some(o) = n.as_object() {
                            merged.extend(o.clone());
                        }
                        Some(Value::Object(merged))
                    }
                    (Some(n), _) => Some(
                        n.as_object()
                            .map(|o| Value::Object(o.clone()))
                            .unwrap_or(json!({})),
                    ),
                    (None, prev) => prev.cloned(),
                };
                let mut item = Map::new();
                item.insert("type".into(), json!("tool"));
                item.insert("id".into(), json!(tid));
                item.insert("name".into(), json!(current.name));
                put(&mut item, "executed", data.get("executed"));
                put(&mut item, "native", native.as_ref());
                item.insert("time".into(), json!({"created": current.timestamp, "ran": current.timestamp, "completed": time}));
                let mut metadata = Map::new();
                if success {
                    put(&mut metadata, "metadata", data.get("metadata"));
                    put(&mut metadata, "content", data.get("content"));
                }
                put(&mut metadata, "providerCall", current.call.as_ref());
                metadata.insert("providerResult".into(), Value::Object(result));
                put(
                    &mut metadata,
                    "rawInput",
                    current.raw.as_ref().map(|r| json!(r)).as_ref(),
                );
                let mut state = Map::new();
                state.insert(
                    "status".into(),
                    json!(if success { "completed" } else { "error" }),
                );
                state.insert("input".into(), current.input.clone());
                if success {
                    put(&mut state, "metadata", data.get("metadata"));
                    put(&mut state, "content", data.get("content"));
                } else {
                    let meta = data
                        .get("metadata")
                        .filter(|m| !m.is_null())
                        .cloned()
                        .unwrap_or(current.metadata.clone());
                    state.insert("metadata".into(), meta);
                    put(&mut state, "content", data.get("content"));
                    put(&mut state, "error", data.get("error"));
                }
                item.insert("state".into(), Value::Object(state));
                self.tool(
                    r,
                    current.id.clone(),
                    &amid,
                    &Value::Object(item),
                    Value::Object(metadata),
                    time,
                );
            }
            _ => {}
        }
    }

    /// `render.reconcile(messages)`: what the live events missed, from the projected messages.
    pub(super) async fn reconcile(&self, messages: &[Value]) {
        let mut r = self.render.lock().await;
        let r = &mut *r;
        for message in messages {
            if message.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let mid = message
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let created = to_millis(message.pointer("/time/created"));
            let timestamp = message
                .pointer("/time/completed")
                .filter(|v| !v.is_null())
                .map(|v| to_millis(Some(v)))
                .unwrap_or(created);
            let seen = r.steps.get(&mid).copied();
            if seen.is_none() {
                self.step(
                    r,
                    true,
                    created,
                    projected_part_id(&mid, "step-start"),
                    &mid,
                    vec![("snapshot", message.pointer("/snapshot/start"))],
                );
            }
            let (mut text_ordinal, mut reasoning_ordinal) = (0i64, 0i64);
            for item in message
                .get("content")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "tool" {
                    let status = item
                        .pointer("/state/status")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if status == "streaming" || status == "running" {
                        continue;
                    }
                    let mut metadata = Map::new();
                    put(&mut metadata, "metadata", item.pointer("/state/metadata"));
                    put(&mut metadata, "content", item.pointer("/state/content"));
                    let tid = item.get("id").and_then(Value::as_str).unwrap_or("");
                    self.tool(
                        r,
                        projected_part_id(&mid, &format!("tool-{tid}")),
                        &mid,
                        &item,
                        Value::Object(metadata),
                        timestamp,
                    );
                    continue;
                }
                let ordinal = if ty == "text" {
                    &mut text_ordinal
                } else {
                    &mut reasoning_ordinal
                };
                let n = *ordinal;
                *ordinal += 1;
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                // A part never printed live and still empty has nothing to show.
                if text.is_empty() && !r.printed.contains_key(&key(ty, key(&mid, n))) {
                    continue;
                }
                let metadata = if ty == "reasoning" {
                    item.get("native").cloned()
                } else {
                    None
                };
                self.text(
                    r,
                    ty,
                    projected_part_id(&mid, &format!("{ty}-{n}")),
                    &mid,
                    n,
                    text,
                    metadata.as_ref(),
                    created,
                    timestamp,
                );
            }
            let finish = message.get("finish").filter(|f| truthy(f));
            let tokens = message.get("tokens").filter(|t| truthy(t));
            if seen != Some(true)
                && let (Some(finish), Some(tokens)) = (finish, tokens)
            {
                let cost = message
                    .get("cost")
                    .filter(|c| !c.is_null())
                    .cloned()
                    .unwrap_or(json!(0));
                self.step(
                    r,
                    false,
                    timestamp,
                    projected_part_id(&mid, "step-finish"),
                    &mid,
                    vec![
                        ("reason", Some(finish)),
                        ("snapshot", message.pointer("/snapshot/end")),
                        ("cost", Some(&cost)),
                        ("tokens", Some(tokens)),
                    ],
                );
            }
        }
    }
}

impl Shared {
    pub(super) async fn settle(self: Arc<Self>, stream: EventStream) -> Result<(), String> {
        let mut running = tokio::spawn(self.clone().lifecycle(stream));
        let settled = tokio::select! {
            r = &mut running => match r {
                Ok(r) => r?,
                Err(e) => return Err(e.to_string()),
            },
            _ = crate::signals::stopped() => None,
        };
        let Some(settled) = settled else {
            // The lifecycle is left to itself (`running.catch(() => {})`) until the run is over.
            self.track(running);
            // Requests failing during or after cancellation (e.g. the private server shutting down) are ignored.
            let _ = self.cancel().await;
            return Ok(());
        };
        self.state.lock().phase = Phase::Settled;
        self.reconcile(&settled.messages).await;
        let error = {
            let st = self.state.lock();
            final_error(&settled, st.failure.as_ref(), &st.outcomes)
        };
        if let Some(error) = error {
            self.p.exit.store(1, Ordering::SeqCst);
            self.error(&error);
        }
        Ok(())
    }
}

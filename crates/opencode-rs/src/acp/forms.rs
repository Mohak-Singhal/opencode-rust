//! ACP permission and elicitation form handling.

use super::*;

pub(super) enum Ask {
    Permission {
        event: Value,
        tool: Option<Box<Tracked>>,
        child: Option<Box<Child>>,
    },
    Form {
        form: Value,
        child: Option<Box<Child>>,
        schema: Value,
    },
    Barrier(oneshot::Sender<()>),
}

pub(super) struct AskShared {
    settled: Mutex<HashSet<String>>,
    notify: tokio::sync::Notify,
}

impl Agent {
    pub(super) async fn prompt(
        self: Arc<Self>,
        id: &str,
        blocks: Vec<Value>,
        responded: watch::Receiver<bool>,
    ) -> R<Value> {
        let (cwd, sel) = self.selection(id)?;
        let scope = self
            .sessions
            .lock()
            .get(id)
            .map(|a| a.scope.clone())
            .ok_or_else(|| AcpError::session_not_found(id))?;
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        {
            let mut turns = self.turns.lock();
            if turns.contains_key(id) {
                return Err(AcpError::service_failure(
                    &format!("Session already has an active ACP prompt: {id}"),
                    Some("session"),
                    None,
                ));
            }
            turns.insert(
                id.to_string(),
                Arc::new(TurnCtl {
                    cancel: cancel_tx,
                    done: done_rx,
                }),
            );
        }
        let result = self
            .clone()
            .run_turn(id, &cwd, &sel, &scope, blocks, cancel_rx, responded)
            .await;
        self.turns.lock().remove(id);
        let _ = done_tx.send(true);
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_turn(
        self: Arc<Self>,
        id: &str,
        cwd: &str,
        sel: &Selection,
        scope: &Arc<watch::Sender<bool>>,
        blocks: Vec<Value>,
        mut cancelled: watch::Receiver<bool>,
        responded: watch::Receiver<bool>,
    ) -> R<Value> {
        let catalog = self.catalog(cwd).await?;
        let prepared = prepare(&catalog, &blocks)?;
        let caps = *self.caps.lock();
        let cancelled_result = || Ok(json!({"stopReason": "cancelled", "_meta": {}}));
        if *cancelled.borrow() {
            return cancelled_result();
        }
        let mut stream: EventStream = self
            .client
            .subscribe()
            .await
            .map_err(|_| AcpError::server_unavailable())?;
        match stream.next().await {
            Some(Ok(e)) if s(&e, "type") == "server.connected" => {}
            Some(Ok(e)) => {
                tracing::warn!(kind = s(&e, "type"), "expected server.connected");
                return Err(AcpError::defect());
            }
            _ => return Err(AcpError::server_unavailable()),
        }
        if *cancelled.borrow() {
            return cancelled_result();
        }
        let ctx = Ctx {
            session: id.to_string(),
            cwd: cwd.to_string(),
            start: Some(prepared.start_id.clone()),
            caps,
        };
        // `open`: a follower left by the previous turn stops, and this turn inherits its children and shells.
        let mut st = self.take_background(id, scope).await;
        // ask worker
        let shared = Arc::new(AskShared {
            settled: Mutex::new(HashSet::new()),
            notify: tokio::sync::Notify::new(),
        });
        let (ask_tx, ask_rx) = mpsc::unbounded_channel::<Ask>();
        let worker = tokio::spawn(self.clone().ask_worker(
            id.to_string(),
            cwd.to_string(),
            ask_rx,
            shared.clone(),
            cancelled.clone(),
            ctx.clone(),
            false,
        ));
        // submit
        let c = &self.client;
        if !prepared.synthetic.is_empty() {
            c.call("session.synthetic", Req::new().path("sessionID", id).body(json!({"text": prepared.synthetic.join("\n\n"), "description": "ACP embedded context", "delivery": "steer", "resume": false})))
                .await
                .map_err(classify)?;
        }
        if prepared.start_compaction {
            c.call(
                "session.compact",
                Req::new()
                    .path("sessionID", id)
                    .body(json!({"id": prepared.start_id})),
            )
            .await
            .map_err(classify)?;
        } else if let Some(cmd) = &prepared.command {
            let args = prepared
                .slash
                .as_ref()
                .map(|(_, a)| a.clone())
                .unwrap_or_default();
            c.call("session.command", Req::new().path("sessionID", id).body(json!({"name": cmd.get("name"), "text": args, "files": prepared.files, "delivery": "steer"})))
                .await
                .map_err(classify)?;
            drop(ask_tx);
            let _ = worker.await;
            return Ok(json!({"stopReason": "end_turn", "_meta": {}}));
        } else {
            c.call("session.prompt", Req::new().path("sessionID", id).body(json!({"id": prepared.start_id, "text": prepared.text, "files": prepared.files, "delivery": "steer"})))
                .await
                .map_err(classify)?;
        }
        let emit = |outs: Vec<Out>, st_asks: &AskShared| self.emit(&ctx, outs, &ask_tx, st_asks);
        let mut interrupted = false;
        let terminal: &str = loop {
            tokio::select! {
                next = stream.next() => match next {
                    Some(Ok(event)) => {
                        let (outs, term) = fold(&mut st, &event, &ctx);
                        emit(outs, &shared);
                        if let Some(t) = term { break t; }
                    }
                    _ => return Err(AcpError::server_unavailable()),
                },
                _ = cancelled.changed() => {
                    interrupted = true;
                    if let Err(e) = self.client.call("session.interrupt", Req::new().path("sessionID", id)).await {
                        tracing::warn!(cause = %e, "ACP server interrupt failed");
                    }
                    if !st.started { break "interrupted"; }
                    let drained = tokio::time::timeout(Duration::from_secs(5), async {
                        while let Some(Ok(event)) = stream.next().await {
                            let (outs, term) = fold(&mut st, &event, &ctx);
                            emit(outs, &shared);
                            if term.is_some() { return true; }
                        }
                        false
                    }).await;
                    if !matches!(drained, Ok(true)) {
                        let outs = abandon(&mut st, &ctx);
                        emit(outs, &shared);
                    }
                    break "interrupted";
                }
            }
        };
        // every queued ask answers before the prompt responds
        let (btx, brx) = oneshot::channel();
        let _ = ask_tx.send(Ask::Barrier(btx));
        let _ = brx.await;
        drop(ask_tx);
        // `handoff`: children and background shells outlive the turn (and a cancelled one), so their updates, asks and
        // the turns their reports and notices wake still reach the client.
        self.hand_off(id, scope, stream, st.clone(), ctx.clone(), responded);
        let terminal = if interrupted { "interrupted" } else { terminal };
        if terminal != "interrupted"
            && let Some(error) = st.step_error.clone().or(st.execution_error.clone())
        {
            let ty = s(&error, "type");
            if ty == "provider.auth" {
                return Err(AcpError::auth_required());
            }
            if ty != "aborted" && ty != "provider.content-filter" {
                let msg = s(&error, "message");
                return Err(AcpError::service_failure(
                    if msg.is_empty() {
                        "OpenCode prompt failed"
                    } else {
                        msg
                    },
                    Some("session"),
                    Some(ty),
                ));
            }
        }
        // usage update
        if let Some(last) = st.usage_last {
            let used: i64 = last.iter().sum();
            let model = sel
                .model
                .clone()
                .or_else(|| self.selection(id).ok().and_then(|(_, s)| s.model))
                .unwrap_or(catalog.default_model.clone());
            let size = find_model(&catalog, s(&model, "providerID"), s(&model, "id"))
                .and_then(|m| m.pointer("/limit/context"))
                .and_then(Value::as_f64)
                .filter(|c| *c > 0.0);
            if used > 0
                && let Some(size) = size
            {
                match self
                    .client
                    .call("session.get", Req::new().path("sessionID", id))
                    .await
                {
                    Ok(v) => {
                        let cost = v.pointer("/data/cost").cloned().unwrap_or(json!(0));
                        self.conn.update(id, json!({"sessionUpdate": "usage_update", "used": used, "size": size as i64, "cost": {"amount": cost, "currency": "USD"}}));
                    }
                    Err(e) => tracing::warn!(cause = %e, "ACP usage update failed"),
                }
            }
        }
        let error_type = st
            .step_error
            .as_ref()
            .or(st.execution_error.as_ref())
            .map(|e| s(e, "type").to_string());
        let stop = if terminal == "interrupted" || error_type.as_deref() == Some("aborted") {
            "cancelled"
        } else if st.finish.as_deref() == Some("length") {
            "max_tokens"
        } else if st.finish.as_deref() == Some("content-filter")
            || error_type.as_deref() == Some("provider.content-filter")
        {
            "refusal"
        } else {
            "end_turn"
        };
        let mut response = json!({"stopReason": stop});
        if let Some(t) = st.usage_turn {
            let mut usage = json!({"inputTokens": t[0], "outputTokens": t[1], "totalTokens": t.iter().sum::<i64>()});
            if t[2] > 0 {
                usage["thoughtTokens"] = json!(t[2]);
            }
            if t[3] > 0 {
                usage["cachedReadTokens"] = json!(t[3]);
            }
            if t[4] > 0 {
                usage["cachedWriteTokens"] = json!(t[4]);
            }
            response["usage"] = usage;
        }
        response["_meta"] = match st.retries.get(id) {
            Some(r) => json!({"opencode/retry": r}),
            None => json!({}),
        };
        Ok(response)
    }

    /// `interpret`: sends a fold's outputs.
    pub(super) fn emit(
        &self,
        ctx: &Ctx,
        outs: Vec<Out>,
        ask_tx: &mpsc::UnboundedSender<Ask>,
        shared: &AskShared,
    ) {
        for o in outs {
            match o {
                Out::Update(u) => self.conn.update(&ctx.session, u),
                Out::Child(u) => self.conn.notify(CHILD_UPDATE_METHOD, u),
                Out::Permission { event, tool, child } => {
                    let _ = ask_tx.send(Ask::Permission { event, tool, child });
                }
                Out::Form { form, child } => match form_schema(&form, ctx.caps) {
                    Some(schema) => {
                        let _ = ask_tx.send(Ask::Form {
                            form,
                            child,
                            schema,
                        });
                    }
                    None => {
                        let client = self.client.clone();
                        tokio::spawn(async move {
                            cancel_form(
                                &client,
                                &form,
                                form.pointer("/metadata/kind").and_then(Value::as_str)
                                    == Some("question"),
                            )
                            .await
                        });
                    }
                },
                Out::Settled(sid) => {
                    shared.settled.lock().insert(sid);
                    shared.notify.notify_waiters();
                }
            }
        }
    }

    /// `open`: take over what the previous turn of this attachment left: stop its follower and inherit its
    /// children, open children and background shells.
    pub(super) async fn take_background(
        &self,
        id: &str,
        scope: &Arc<watch::Sender<bool>>,
    ) -> TurnState {
        let previous = {
            let mut backgrounds = self.backgrounds.lock();
            match backgrounds.get(id) {
                Some(b) if Arc::ptr_eq(&b.scope, scope) => backgrounds.remove(id),
                Some(_) => {
                    backgrounds.remove(id);
                    None
                }
                None => None,
            }
        };
        let Some(previous) = previous else {
            return TurnState::default();
        };
        if let Some((stop, handle)) = previous.follower {
            let _ = stop.send(true);
            let _ = handle.await;
        }
        let inherited = previous.state.lock();
        inherit(&inherited)
    }

    /// `handoff`: with children or background shells still pending, forks the follower into the session's scope once
    /// the prompt's response was sent; otherwise keeps the turn's children for the next prompt. Nothing is kept for a
    /// session that was detached or attached again.
    pub(super) fn hand_off(
        self: &Arc<Self>,
        id: &str,
        scope: &Arc<watch::Sender<bool>>,
        stream: EventStream,
        st: TurnState,
        ctx: Ctx,
        responded: watch::Receiver<bool>,
    ) {
        let current = self
            .sessions
            .lock()
            .get(id)
            .is_some_and(|a| Arc::ptr_eq(&a.scope, scope));
        if !current || *scope.borrow() {
            return;
        }
        if !pending(&st) {
            if !st.children.is_empty() {
                self.backgrounds.lock().insert(
                    id.into(),
                    Background {
                        scope: scope.clone(),
                        state: Arc::new(Mutex::new(st)),
                        follower: None,
                    },
                );
            }
            return;
        }
        let state = Arc::new(Mutex::new(TurnState {
            started: false,
            ..st
        }));
        let (stop_tx, stop) = watch::channel(false);
        let ctx = Ctx { start: None, ..ctx };
        let handle = tokio::spawn(self.clone().follow_background(
            stream,
            state.clone(),
            ctx,
            scope.subscribe(),
            stop,
            responded,
        ));
        self.backgrounds.lock().insert(
            id.into(),
            Background {
                scope: scope.clone(),
                state,
                follower: Some((stop_tx, handle)),
            },
        );
    }

    /// `followBackground`: after the prompt's response, folds the feed (children, and root turns their reports or
    /// background shells' notices start) until a root turn ends with nothing pending, then waits for the asks. Stops
    /// early when the session's scope closes (close, delete, attached again), the next prompt takes over, or the feed
    /// ends.
    pub(super) async fn follow_background(
        self: Arc<Self>,
        mut stream: EventStream,
        state: Arc<Mutex<TurnState>>,
        ctx: Ctx,
        mut scope: watch::Receiver<bool>,
        mut stop: watch::Receiver<bool>,
        mut responded: watch::Receiver<bool>,
    ) {
        tokio::select! {
            _ = responded.wait_for(|r| *r) => {}
            _ = scope.wait_for(|closed| *closed) => return,
            _ = stop.wait_for(|s| *s) => return,
        }
        let shared = Arc::new(AskShared {
            settled: Mutex::new(HashSet::new()),
            notify: tokio::sync::Notify::new(),
        });
        let (ask_tx, ask_rx) = mpsc::unbounded_channel::<Ask>();
        let mut closed = scope.clone();
        let (cancel_tx, cancel) = watch::channel(false);
        let worker = tokio::spawn(self.clone().ask_worker(
            ctx.session.clone(),
            ctx.cwd.clone(),
            ask_rx,
            shared.clone(),
            cancel,
            ctx.clone(),
            true,
        ));
        loop {
            let event = tokio::select! {
                next = stream.next() => match next {
                    Some(Ok(event)) => event,
                    _ => break,
                },
                _ = closed.wait_for(|closed| *closed) => break,
                _ = stop.wait_for(|s| *s) => break,
            };
            let (outs, terminal, waiting) = {
                let mut st = state.lock();
                let (outs, terminal) = fold(&mut st, &event, &ctx);
                (outs, terminal, pending(&st))
            };
            self.emit(&ctx, outs, &ask_tx, &shared);
            if terminal.is_some() && !waiting {
                let (btx, brx) = oneshot::channel();
                let _ = ask_tx.send(Ask::Barrier(btx));
                tokio::select! {
                    _ = brx => {}
                    _ = closed.wait_for(|closed| *closed) => {}
                    _ = stop.wait_for(|s| *s) => {}
                }
                break;
            }
        }
        // Interrupted followers answer the ask in progress with its fallback and drop the rest.
        let _ = cancel_tx.send(*scope.borrow() || *stop.borrow());
        drop(ask_tx);
        let _ = worker.await;
    }

    /// Answers queued asks one at a time. `cancelled` is the turn's cancellation, or for a background follower the
    /// session's scope: closing it answers the ask in progress with its fallback and drops the rest.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn ask_worker(
        self: Arc<Self>,
        root: String,
        cwd: String,
        mut rx: mpsc::UnboundedReceiver<Ask>,
        shared: Arc<AskShared>,
        cancelled: watch::Receiver<bool>,
        ctx: Ctx,
        background: bool,
    ) {
        while let Some(ask) = rx.recv().await {
            if background && *cancelled.borrow() {
                break;
            }
            let (ask_id, fallback, method, params) = match &ask {
                Ask::Barrier(_) => {
                    if let Ask::Barrier(tx) = ask {
                        let _ = tx.send(());
                    }
                    continue;
                }
                Ask::Permission { event, tool, child } => {
                    let data = event.get("data").cloned().unwrap_or(Value::Null);
                    (
                        s(&data, "id").to_string(),
                        "reject",
                        "session/request_permission",
                        permission_params(&root, &cwd, &data, tool.as_deref(), child.as_deref()),
                    )
                }
                Ask::Form {
                    form,
                    child,
                    schema,
                } => {
                    let tool_sent = child.as_ref().is_none_or(|c| project_child(&ctx, c));
                    let mut p = json!({"mode": "form", "sessionId": root});
                    if tool_sent
                        && let Some(t) = form.pointer("/metadata/tool/id").and_then(Value::as_str)
                    {
                        p["toolCallId"] = json!(match child {
                            Some(c) => format!("{}:{t}", c.id),
                            None => t.to_string(),
                        });
                    }
                    let title = s(form, "title");
                    p["message"] = json!(match child
                        .as_ref()
                        .and_then(|c| c.title.as_ref())
                        .filter(|t| !t.is_empty())
                    {
                        Some(ct) => format!("{ct}: {title}"),
                        None => title.to_string(),
                    });
                    p["requestedSchema"] = schema.clone();
                    (s(form, "id").to_string(), "cancel", "elicitation/create", p)
                }
            };
            let is_settled = || shared.settled.lock().contains(&ask_id);
            let outcome: Option<Value> = if *cancelled.borrow() {
                None
            } else if is_settled() {
                continue;
            } else {
                let (rid, response) = self.conn.request(method, params);
                let mut c2 = cancelled.clone();
                let notified = shared.notify.notified();
                tokio::pin!(notified);
                let mut response = response;
                loop {
                    tokio::select! {
                        r = &mut response => break r.ok().and_then(|r| r.ok()),
                        _ = c2.changed() => { self.conn.cancel_request(rid); break None; }
                        _ = &mut notified => {
                            if is_settled() { self.conn.cancel_request(rid); break Some(json!({"__settled": true})); }
                            notified.set(shared.notify.notified());
                        }
                    }
                }
            };
            if outcome
                .as_ref()
                .is_some_and(|o| o.get("__settled").is_some())
            {
                continue;
            }
            match ask {
                Ask::Permission { event, .. } => {
                    let data = event.get("data").cloned().unwrap_or(Value::Null);
                    let decision = outcome
                        .as_ref()
                        .filter(|o| {
                            o.pointer("/outcome/outcome").and_then(Value::as_str)
                                == Some("selected")
                        })
                        .and_then(|o| o.pointer("/outcome/optionId").and_then(Value::as_str))
                        .filter(|d| *d == "once" || *d == "always")
                        .unwrap_or(fallback);
                    let _ = self
                        .client
                        .call(
                            "session.permission.reply",
                            Req::new()
                                .path("sessionID", s(&data, "sessionID"))
                                .path("requestID", s(&data, "id"))
                                .body(json!({"decision": decision})),
                        )
                        .await;
                }
                Ask::Form { form, .. } => {
                    let answer = outcome
                        .as_ref()
                        .filter(|o| s(o, "action") == "accept")
                        .and_then(|o| form_answer(&form, o.get("content").unwrap_or(&json!({}))));
                    match answer {
                        Some(a) => {
                            let r = self
                                .client
                                .call(
                                    "session.form.reply",
                                    Req::new()
                                        .path("sessionID", s(&form, "sessionID"))
                                        .path("formID", s(&form, "id"))
                                        .body(json!({"answer": a})),
                                )
                                .await;
                            if let Err(e) = r
                                && !matches!(
                                    e.tag(),
                                    Some("FormAlreadySettledError") | Some("FormNotFoundError")
                                )
                            {
                                tracing::warn!(cause = %e, "ACP form reply failed");
                                cancel_form(&self.client, &form, false).await;
                            }
                        }
                        None => cancel_form(&self.client, &form, false).await,
                    }
                }
                Ask::Barrier(_) => {}
            }
        }
    }
}

async fn cancel_form(client: &Client, form: &Value, unshown_question: bool) {
    let mut req = Req::new()
        .path("sessionID", s(form, "sessionID"))
        .path("formID", s(form, "id"));
    if unshown_question {
        req = req.query("message", json!(UNSHOWN_QUESTION));
    }
    match client.call("session.form.cancel", req).await {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.tag(),
                Some("FormAlreadySettledError") | Some("FormNotFoundError")
            ) => {}
        Err(_) => {
            let _ = client
                .call(
                    "session.interrupt",
                    Req::new().path("sessionID", s(form, "sessionID")),
                )
                .await;
        }
    }
}

pub(super) fn permission_params(
    root: &str,
    cwd: &str,
    data: &Value,
    tool: Option<&Tracked>,
    child: Option<&Child>,
) -> Value {
    let tool_name = tool
        .map(|t| t.name.clone())
        .unwrap_or_else(|| s(data, "action").to_string());
    let input = tool
        .map(|t| t.input.clone())
        .or_else(|| data.get("metadata").filter(|m| m.is_object()).cloned())
        .unwrap_or(json!({}));
    let str_of = |k: &str| input.get(k).and_then(Value::as_str).map(String::from);
    let previews = permission_previews(&tool_name, &input, data.get("metadata"), cwd);
    let title = match canonical(&tool_name).as_str() {
        _ if previews.len() > 1 => Some(format!("{} files", previews.len())),
        "external_directory" => str_of("description")
            .or_else(|| str_of("command"))
            .or_else(|| str_of("parentDir")),
        "webfetch" => str_of("url"),
        "websearch" => str_of("query"),
        "grep" | "glob" => str_of("pattern"),
        "read" | "edit" | "write" | "patch" => str_of("path")
            .or_else(|| str_of("filePath"))
            .or_else(|| previews.first().map(|p| s(p, "path").to_string())),
        _ => None,
    };
    let prefixed = |id: &str| match child {
        Some(c) => format!("{}:{id}", c.id),
        None => id.to_string(),
    };
    let title = title.map(|t| {
        match child
            .and_then(|c| c.title.as_ref())
            .filter(|t| !t.is_empty())
        {
            Some(ct) => format!("{ct}: {t}"),
            None => t,
        }
    });
    let call_id = prefixed(tool.map(|t| t.id.as_str()).unwrap_or(s(data, "id")));
    let mut call = pending_tool_call(
        &call_id,
        &tool_name,
        &input,
        title.as_deref().or(child.and_then(|c| c.title.as_deref())),
        cwd,
    );
    let mut locs = locations(&tool_name, &input, cwd);
    if locs.as_array().is_some_and(|a| a.is_empty())
        && ["read", "edit", "external_directory"].contains(&s(data, "action"))
    {
        let mut seen: Vec<String> = vec![];
        for r in data
            .get("resources")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let r = r.as_str().unwrap_or("").trim_end_matches("/*").to_string();
            if r.is_empty() || r.contains('*') || r.contains('?') {
                continue;
            }
            let a = absolutize(&r, cwd);
            if !seen.contains(&a) {
                seen.push(a);
            }
        }
        locs = Value::Array(seen.into_iter().map(|p| json!({"path": p})).collect());
    }
    let o = call.as_object_mut().unwrap();
    match tool {
        Some(t) => {
            o.insert("name".into(), json!(t.name));
        }
        None => {
            o.remove("name");
            o.remove("rawInput");
        }
    }
    o.insert("locations".into(), locs);
    if !previews.is_empty() {
        o.insert("content".into(), Value::Array(previews));
    }
    if let Some(c) = child {
        o.insert("_meta".into(), child_meta(c));
    }
    json!({
        "sessionId": root,
        "toolCall": call,
        "options": [
            {"optionId": "once", "kind": "allow_once", "name": "Allow once"},
            {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
            {"optionId": "reject", "kind": "reject_once", "name": "Reject"},
        ],
    })
}

/// `requestedSchema(form, caps)`
pub(super) fn form_schema(form: &Value, caps: Caps) -> Option<Value> {
    if !caps.form_elicitation {
        return None;
    }
    let kind = form.pointer("/metadata/kind").and_then(Value::as_str)?;
    if kind != "question" && kind != "websearch.provider" {
        return None;
    }
    let fields = form
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let credential = regex::Regex::new(
        r"(?i)password|passphrase|secret|token|api[_ -]?key|credential|private[_ -]?key",
    )
    .unwrap();
    for f in &fields {
        let mut texts = vec![
            s(f, "key").to_string(),
            s(f, "title").to_string(),
            s(f, "description").to_string(),
        ];
        if matches!(s(f, "type"), "string" | "multiselect") {
            texts.extend(
                f.get("options")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|o| s(o, "label").to_string()),
            );
        }
        if texts
            .iter()
            .any(|t| !t.is_empty() && credential.is_match(t))
        {
            return None;
        }
        if s(f, "type") == "external"
            || f.get("when")
                .and_then(Value::as_array)
                .is_some_and(|w| !w.is_empty())
        {
            return None;
        }
        if f.get("hidden") == Some(&json!(true))
            && f.get("required") == Some(&json!(true))
            && f.get("default").is_none()
        {
            return None;
        }
    }
    let keys: HashSet<String> = fields.iter().map(|f| s(f, "key").to_string()).collect();
    let visible: Vec<&Value> = fields
        .iter()
        .filter(|f| f.get("hidden") != Some(&json!(true)))
        .collect();
    let has_options = |f: &Value| s(f, "type") == "multiselect" || f.get("options").is_some();
    for f in &visible {
        if !matches!(s(f, "type"), "string" | "multiselect") || !has_options(f) {
            continue;
        }
        let values: HashSet<String> = f
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|o| s(o, "value").to_string())
            .collect();
        let defaults: Vec<String> = match f.get("default") {
            Some(Value::String(d)) => vec![d.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        if defaults.iter().any(|d| !values.contains(d)) {
            return None;
        }
        if f.get("custom") == Some(&json!(true)) {
            if f.get("required") == Some(&json!(true))
                || keys.contains(&format!("{}_custom", s(f, "key")))
            {
                return None;
            }
            if s(f, "type") == "multiselect"
                && (f.get("minItems").is_some() || f.get("maxItems").is_some())
            {
                return None;
            }
        }
    }
    let mut properties = Map::new();
    let clean = |v: Value| -> Value {
        match v {
            Value::Object(o) => {
                Value::Object(o.into_iter().filter(|(_, v)| !v.is_null()).collect())
            }
            v => v,
        }
    };
    for f in &visible {
        let key = s(f, "key").to_string();
        let required = f.get("required") == Some(&json!(true));
        let base = |extra: Value| {
            let mut o = json!({"title": f.get("title"), "description": f.get("description")});
            if let Value::Object(e) = extra {
                o.as_object_mut().unwrap().extend(e);
            }
            o
        };
        let string_constraints = || {
            let min = f.get("minLength").and_then(Value::as_i64);
            json!({"format": f.get("format"), "minLength": if required { Some(min.unwrap_or(0).max(1)) } else { min }, "maxLength": f.get("maxLength"), "pattern": f.get("pattern")})
        };
        let options = || -> Value {
            Value::Array(f.get("options").and_then(Value::as_array).cloned().unwrap_or_default().iter().map(|o| clean(json!({"const": o.get("value"), "title": o.get("label"), "description": o.get("description")}))).collect())
        };
        let other = |desc: &str| {
            let mut o = json!({"type": "string", "title": format!("{} (other)", f.get("title").and_then(Value::as_str).unwrap_or(&key)), "description": desc});
            if s(f, "type") == "string"
                && let Value::Object(c) = string_constraints()
            {
                o.as_object_mut().unwrap().extend(c);
            }
            clean(o)
        };
        match s(f, "type") {
            "string" if !has_options(f) => {
                let mut p = base(json!({"type": "string"}));
                if let Value::Object(c) = string_constraints() {
                    p.as_object_mut().unwrap().extend(c);
                }
                p["default"] = f.get("default").cloned().unwrap_or(Value::Null);
                properties.insert(key.clone(), clean(reorder_type(p)));
            }
            "string" => {
                let p = base(
                    json!({"type": "string", "oneOf": options(), "default": f.get("default")}),
                );
                properties.insert(key.clone(), clean(reorder_type(p)));
                if f.get("custom") == Some(&json!(true)) {
                    properties.insert(format!("{key}_custom"), other("Type your own answer"));
                }
            }
            "multiselect" => {
                let min = f.get("minItems").and_then(Value::as_i64);
                let p = base(
                    json!({"type": "array", "items": {"anyOf": options()}, "minItems": if required { Some(min.unwrap_or(0).max(1)) } else { min }, "maxItems": f.get("maxItems"), "default": f.get("default")}),
                );
                properties.insert(key.clone(), clean(reorder_type(p)));
                if f.get("custom") == Some(&json!(true)) {
                    properties.insert(format!("{key}_custom"), other("Add your own answer"));
                }
            }
            "number" | "integer" => {
                let p = base(
                    json!({"type": s(f, "type"), "minimum": f.get("minimum"), "maximum": f.get("maximum"), "default": f.get("default")}),
                );
                properties.insert(key.clone(), clean(reorder_type(p)));
            }
            _ => {
                let p = base(json!({"type": "boolean", "default": f.get("default")}));
                properties.insert(key.clone(), clean(reorder_type(p)));
            }
        }
    }
    Some(
        json!({"type": "object", "properties": properties, "required": visible.iter().filter(|f| f.get("required") == Some(&json!(true))).map(|f| f.get("key")).collect::<Vec<_>>()}),
    )
}

fn reorder_type(v: Value) -> Value {
    let Value::Object(mut o) = v else { return v };
    let mut out = Map::new();
    if let Some(t) = o.remove("type") {
        out.insert("type".into(), t);
    }
    out.extend(o);
    Value::Object(out)
}

/// `answer(form, response.content)`
pub(super) fn form_answer(form: &Value, content: &Value) -> Option<Value> {
    let content = content.as_object()?;
    let mut out = Map::new();
    for f in form
        .get("fields")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let key = s(&f, "key").to_string();
        let value = if s(&f, "type") != "external" && f.get("hidden") == Some(&json!(true)) {
            f.get("default").cloned()
        } else {
            let value = content.get(&key).cloned();
            let selectable = matches!(s(&f, "type"), "string" | "multiselect")
                && f.get("custom") == Some(&json!(true))
                && (s(&f, "type") == "multiselect" || f.get("options").is_some());
            match content
                .get(&format!("{key}_custom"))
                .and_then(Value::as_str)
                .filter(|c| selectable && !c.trim().is_empty())
            {
                None => value,
                Some(custom) if s(&f, "type") == "string" => Some(json!(custom)),
                Some(custom) => match value {
                    Some(Value::Array(mut a)) => {
                        a.push(json!(custom));
                        Some(Value::Array(a))
                    }
                    _ => Some(json!([custom])),
                },
            }
        };
        if let Some(v) = value.filter(|v| !v.is_null()) {
            out.insert(key, v);
        }
    }
    Some(Value::Object(out))
}

// ---------------------------------------------------------------------------------------------
// selection / catalog event subscription (`acp/sessions.ts`, `acp/catalog.ts`)

pub(super) async fn watch_events(agent: Arc<Agent>) {
    let Ok(mut stream) = agent.client.subscribe().await else {
        tracing::warn!("ACP selection event stream failed");
        return;
    };
    while let Some(Ok(event)) = stream.next().await {
        let ty = s(&event, "type").to_string();
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        match ty.as_str() {
            "session.model.selected" | "session.agent.selected" => {
                let sid = s(&data, "sessionID").to_string();
                let before = {
                    let mut sessions = agent.sessions.lock();
                    let Some(a) = sessions.get_mut(&sid) else {
                        continue;
                    };
                    let before = (a.cwd.clone(), a.selection.clone());
                    if ty == "session.model.selected" {
                        a.selection.model = data.get("model").cloned();
                    } else {
                        a.selection.mode =
                            data.get("agent").and_then(Value::as_str).map(String::from);
                    }
                    (before, a.selection.clone())
                };
                let ((cwd, old), new) = before;
                if let Ok(catalog) = agent.catalog(&cwd).await {
                    let (a, b) = (
                        config_options(&catalog, &old),
                        config_options(&catalog, &new),
                    );
                    if a != b {
                        agent.conn.update(
                            &sid,
                            json!({"sessionUpdate": "config_option_update", "configOptions": b}),
                        );
                    }
                }
            }
            "model.updated" | "agent.updated" | "command.updated" => {
                let dir = event
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(fs_resolve);
                let attached: Vec<(String, String, Selection)> = agent
                    .sessions
                    .lock()
                    .iter()
                    .map(|(id, a)| (id.clone(), a.cwd.clone(), a.selection.clone()))
                    .collect();
                let cwds: HashSet<String> = attached
                    .iter()
                    .map(|(_, c, _)| c.clone())
                    .filter(|c| dir.as_ref().is_none_or(|d| fs_resolve(c) == *d))
                    .collect();
                for cwd in cwds {
                    let previous = agent.catalogs.lock().await.get(&fs_resolve(&cwd)).cloned();
                    let Ok(next) = agent.reload(&cwd).await else {
                        continue;
                    };
                    let Some(previous) = previous else { continue };
                    for (id, c, sel) in attached.iter().filter(|(_, c, _)| *c == cwd) {
                        let _ = c;
                        let (a, b) = (config_options(&previous, sel), config_options(&next, sel));
                        if a != b {
                            agent.conn.update(id, json!({"sessionUpdate": "config_option_update", "configOptions": b}));
                        }
                        if previous.commands != next.commands {
                            agent.conn.update(id, json!({"sessionUpdate": "available_commands_update", "availableCommands": available_commands(&next)}));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------------
// entry (`handlers/acp.ts`)

//! ACP permission and elicitation form handling.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::content::{Prepared, prepare};
use super::elicitation::{form_answer, form_schema, permission_params};
use super::protocol::{Catalog, R, Selection, TurnCtl, classify, find_model, s};
use super::turn::{
    Child, Ctx, Out, Tracked, TurnState, abandon, fold, inherit, pending, project_child,
};
use super::{AcpError, Agent, Background, CHILD_UPDATE_METHOD, UNSHOWN_QUESTION};
use crate::client::{Client, EventStream, Req};

/// One queued ask (permission or form) with its fallback.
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
        self.restore_mcp(id, &cwd).await?;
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

    #[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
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
        if self.submit(id, &prepared).await? {
            drop(ask_tx);
            let _ = worker.await;
            return Ok(json!({"stopReason": "end_turn", "_meta": {}}));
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
            check_terminal_error(&error)?;
        }
        if let Some(last) = st.usage_last {
            self.send_usage_update(id, sel, &catalog, last).await;
        }
        Ok(stop_response(&st, id, terminal))
    }

    /// Sends the turn's input (embedded context, then a compaction, a command or the prompt). Returns true when the
    /// turn was a command, which ends without streaming.
    async fn submit(&self, id: &str, prepared: &Prepared) -> R<bool> {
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
            return Ok(true);
        } else {
            c.call("session.prompt", Req::new().path("sessionID", id).body(json!({"id": prepared.start_id, "text": prepared.text, "files": prepared.files, "delivery": "steer"})))
                .await
                .map_err(classify)?;
        }
        Ok(false)
    }

    /// Reports context usage once a turn ends, when the model's context size is known.
    async fn send_usage_update(
        &self,
        id: &str,
        sel: &Selection,
        catalog: &Catalog,
        last: [i64; 5],
    ) {
        let used: i64 = last.iter().sum();
        let model = sel
            .model
            .clone()
            .or_else(|| self.selection(id).ok().and_then(|(_, s)| s.model))
            .unwrap_or(catalog.default_model.clone());
        let size = find_model(catalog, s(&model, "providerID"), s(&model, "id"))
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
    #[allow(clippy::too_many_arguments)] // reason: mirrors the upstream call shape; a parameter struct would touch every caller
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

/// The error a failed turn ends with, unless it was an abort or a content filter.
fn check_terminal_error(error: &Value) -> R<()> {
    let ty = s(error, "type");
    if ty == "provider.auth" {
        return Err(AcpError::auth_required());
    }
    if ty != "aborted" && ty != "provider.content-filter" {
        let msg = s(error, "message");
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
    Ok(())
}

fn stop_response(st: &TurnState, id: &str, terminal: &str) -> Value {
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
    response
}

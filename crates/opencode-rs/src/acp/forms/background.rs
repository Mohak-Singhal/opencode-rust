//! Background hand-off/following and the ask worker for ACP forms
//! (`Agent` methods extracted from `forms.rs`; behavior-neutral relocation).

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::super::elicitation::{form_answer, permission_params};
use super::super::protocol::s;
use super::super::turn::{Ctx, TurnState, fold, inherit, pending, project_child};
use super::super::{Agent, Background, UNSHOWN_QUESTION};
use super::{Ask, AskShared};
use crate::client::{Client, EventStream, Req};

impl Agent {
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

pub(super) async fn cancel_form(client: &Client, form: &Value, unshown_question: bool) {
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

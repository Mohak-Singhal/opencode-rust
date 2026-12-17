//! The serial prompt queue (`runtime.queue.ts`): admission, sending, turn completion, and settling.

use super::boot::{err_text, resolve_target};
use super::{ActiveTurn, Msg, Resolved, Runtime, Sink2};
use crate::api::Client;
use crate::mini::footer::FooterEvent;
use crate::mini::prompt_shared::{is_compact_command, is_exit_command, is_new_command};
use crate::mini::transport::{Out, ShellWait, Wait, blocker_status, event_id_from_message};
use crate::mini::types::{
    Delivery, EntryKind, FooterPatch, FooterPhase, FooterView, ModelSel, Phase, PromptPart,
    RunPrompt, Source, StreamCommit, SubagentState,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

impl Runtime {
    /// `submit(prompt)` of `runPromptQueue`.
    pub(super) fn submit(&mut self, prompt: RunPrompt) {
        if self.done
            || (prompt.text.trim().is_empty()
                && (prompt.shell || !prompt.parts.iter().any(|p| p.is_file())))
        {
            return;
        }
        if !prompt.shell && is_exit_command(&prompt.text) {
            self.footer.close();
            return;
        }
        let active_ordinary = self.active.as_ref().is_some_and(|a| !a.prompt.shell);
        if active_ordinary
            && !prompt.shell
            && prompt.command.as_ref().and_then(|c| c.source.as_deref()) != Some("skill")
            && !is_new_command(&prompt.text)
            && !is_compact_command(&prompt.text)
            && !self
                .queue
                .iter()
                .any(|q| !q.shell && (is_new_command(&q.text) || is_compact_command(&q.text)))
        {
            let mut sent = prompt.clone();
            sent.message_id = Some(crate::util::message_id());
            self.admission_version += 1;
            let delivery = prompt.delivery.unwrap_or(Delivery::Queue);
            self.on_send(&sent);
            self.admit(sent, delivery);
            return;
        }
        let special =
            !prompt.shell && (is_new_command(&prompt.text) || is_compact_command(&prompt.text));
        self.queue.push_back(prompt);
        if !special {
            self.footer.event(FooterEvent::First(false));
        }
        self.pump_queue();
    }

    fn on_send(&mut self, prompt: &RunPrompt) {
        self.shown = true;
        self.history.push(RunPrompt {
            delivery: None,
            ..prompt.clone()
        });
    }

    /// Admit a prompt into the server queue while a turn runs (`admitPromptTurn`).
    fn admit(&mut self, prompt: RunPrompt, delivery: Delivery) {
        self.admissions_inflight += 1;
        let ctx = self.turn_context();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let r = ctx.send_prompt(&prompt, delivery, true).await;
            let _ = tx.send(Msg::QueueAdmitted {
                error: r.err().map(|e| (prompt, e)),
            });
        });
    }

    fn turn_context(&self) -> TurnContext {
        TurnContext {
            client: self.client.clone(),
            session_id: self.session_id.clone(),
            agent: self.agent.clone(),
            model: self.model.clone(),
            variant: self.variant.clone(),
            location: self.location.clone(),
            tx: self.tx.clone(),
        }
    }

    /// Drain the queue when idle.
    pub(super) fn pump_queue(&mut self) {
        if self.done || self.active.is_some() || self.settling || self.session_id.is_empty() {
            return;
        }
        let connected = self.transport.as_ref().is_some_and(|t| t.connected);
        let Some(prompt) = self.queue.pop_front() else {
            return;
        };
        if !prompt.shell && is_new_command(&prompt.text) {
            self.footer.event(FooterEvent::Patch(FooterPatch {
                phase: Some(FooterPhase::Running),
                status: Some("starting new session".into()),
                notice: Some(String::new()),
                ..Default::default()
            }));
            self.new_session();
            return;
        }
        if !prompt.shell && is_compact_command(&prompt.text) {
            self.footer.event(FooterEvent::Patch(FooterPatch {
                phase: Some(FooterPhase::Running),
                status: Some("compacting session".into()),
                notice: Some(String::new()),
                ..Default::default()
            }));
            let (client, sid, tx) = (
                self.client.clone(),
                self.session_id.clone(),
                self.tx.clone(),
            );
            self.token += 1;
            let token = self.token;
            self.active = Some(ActiveTurn {
                token,
                prompt: prompt.clone(),
                start: Instant::now(),
                version: self.admission_version,
                done: false,
                shell_deadline: None,
            });
            tokio::spawn(async move {
                let r = client.compact(&sid, &crate::util::message_id()).await;
                let _ = tx.send(Msg::CommandSent {
                    token,
                    error: r.err().map(|e| err_text(&e)),
                });
            });
            return;
        }
        if !connected {
            self.queue.push_front(prompt);
            return;
        }
        let mut sent = prompt.clone();
        if !sent.shell {
            sent.message_id = Some(
                sent.message_id
                    .clone()
                    .unwrap_or_else(crate::util::message_id),
            );
        }
        self.token += 1;
        let token = self.token;
        self.footer.event(FooterEvent::TurnSend);
        self.active = Some(ActiveTurn {
            token,
            prompt: sent.clone(),
            start: Instant::now(),
            version: self.admission_version,
            done: false,
            shell_deadline: None,
        });
        self.on_send(&sent);
        let ctx = self.turn_context();
        if sent.shell {
            let mid = crate::util::message_id();
            if let Some(t) = self.transport.as_mut() {
                t.shell_wait = Some(ShellWait {
                    event_id: event_id_from_message(&mid),
                    message_id: mid.clone(),
                    id: None,
                    resolved: false,
                });
                t.out.push(Out::Patch(FooterPatch {
                    phase: Some(FooterPhase::Running),
                    status: Some("running shell".into()),
                    ..Default::default()
                }));
            }
            self.apply_outs();
            tokio::spawn(async move {
                let r = ctx
                    .client
                    .post_value(
                        &format!("/api/session/{}/shell", ctx.session_id),
                        json!({ "id": mid, "command": sent.text }),
                    )
                    .await;
                let _ = ctx.tx.send(Msg::ShellSent {
                    token,
                    error: r.err().map(|e| err_text(&e)),
                });
            });
            return;
        }
        if sent.command.is_some() {
            tokio::spawn(async move {
                let r = ctx
                    .send_prompt(&sent, sent.delivery.unwrap_or(Delivery::Steer), false)
                    .await;
                let _ = ctx.tx.send(Msg::CommandSent {
                    token,
                    error: r.err(),
                });
            });
            return;
        }
        let mid = sent
            .message_id
            .clone()
            .expect("message_id was assigned above for non-shell prompts");
        if let Some(t) = self.transport.as_mut() {
            t.wait = Some(Wait {
                message_id: mid.clone(),
                failure_message_id: mid,
                ..Default::default()
            });
        }
        tokio::spawn(async move {
            match ctx
                .send_prompt(&sent, sent.delivery.unwrap_or(Delivery::Steer), false)
                .await
            {
                Ok(()) => {
                    let messages = ctx.settle().await;
                    let _ = ctx.tx.send(Msg::TurnSettled { token, messages });
                }
                Err(e) => {
                    let _ = ctx.tx.send(Msg::TurnFailed { token, error: e });
                }
            }
        });
    }

    /// The active turn ended: duration, then the next queued item or idle.
    pub(super) fn finish_turn(&mut self) {
        let Some(a) = self.active.take() else { return };
        if !a.prompt.shell
            && !(is_new_command(&a.prompt.text) || is_compact_command(&a.prompt.text))
        {
            if a.prompt.message_id.is_some() {
                let mid = a.prompt.message_id.clone();
                self.local_rows
                    .retain(|r| r.kind != EntryKind::User || r.message_id != mid);
            }
            let duration = crate::util::locale::duration(a.start.elapsed().as_millis() as i64);
            self.footer.event(FooterEvent::TurnDuration(duration));
        }
        if a.version != self.admission_version || self.admissions_inflight > 0 {
            self.settling = true;
            let ctx = self.turn_context();
            tokio::spawn(async move {
                let messages = ctx.settle().await;
                let _ = ctx.tx.send(Msg::Settled { messages });
            });
            return;
        }
        self.after_turn();
    }

    pub(super) fn after_turn(&mut self) {
        if self.queue.is_empty() {
            self.footer.event(FooterEvent::TurnIdle);
        }
        self.pump_queue();
    }

    pub(super) fn render_settled(&mut self, messages: Vec<Value>) {
        if let Some(t) = self.transport.as_mut() {
            for m in &messages {
                t.render_message(m, true);
            }
            let status = blocker_status(&t.view).to_string();
            t.paint_idle(&status);
        }
        self.apply_outs();
    }

    fn new_session(&mut self) {
        self.token += 1;
        let token = self.token;
        self.active = Some(ActiveTurn {
            token,
            prompt: RunPrompt::text("/new"),
            start: Instant::now(),
            version: self.admission_version,
            done: false,
            shell_deadline: None,
        });
        let client = self.client.clone();
        let tx = self.tx.clone();
        let dir = match self.config.str("session.new_location") {
            Some("current") => self.location.clone(),
            _ => self.directory.clone(),
        };
        let model = self.model.clone().map(|m| (m, self.variant.clone()));
        let agent = self.agent.clone();
        let env = self
            .opts
            .service
            .as_ref()
            .map(|_| serde_json::to_value(&self.opts.environment).unwrap_or(Value::Null));
        tokio::spawn(async move {
            let r = resolve_target(client, dir, None, false, false, model, agent, env).await;
            let _ = tx.send(Msg::NewSession(r));
        });
    }

    pub(super) fn on_new_session(&mut self, r: Result<Resolved, String>) {
        self.active = None;
        match r {
            Ok(r) => {
                let mut sink = Sink2 {
                    split: &mut self.split,
                };
                self.footer.idle(&mut sink);
                if let Some(h) = self.connect_task.take() {
                    h.abort();
                }
                self.transport = None;
                self.shown = false;
                self.session_id = r.session.id.clone();
                self.session_title = r.session.title.clone();
                let t = self.session_title.clone();
                self.set_title(t.as_deref());
                self.agent = r.agent.or(self.agent.clone());
                self.location = r.location;
                self.model = r.model;
                self.variant = r.variant;
                self.footer.event(FooterEvent::Agent(self.agent.clone()));
                self.history.clear();
                self.local_rows.clear();
                self.footer
                    .event(FooterEvent::Subagent(SubagentState::default()));
                self.footer.event(FooterEvent::View(FooterView::Prompt));
                self.footer.event(FooterEvent::QueuedPrompts(vec![]));
                self.footer.event(FooterEvent::Patch(FooterPatch {
                    phase: Some(FooterPhase::Idle),
                    usage: Some(None),
                    first: Some(true),
                    ..Default::default()
                }));
                self.footer.append(StreamCommit {
                    kind: EntryKind::System,
                    text: format!("new session {}", self.session_id),
                    phase: Phase::Final,
                    source: Source::System,
                    ..Default::default()
                });
                self.ensure_stream();
            }
            Err(e) => {
                self.footer.event(FooterEvent::Patch(FooterPatch {
                    phase: Some(FooterPhase::Idle),
                    status: Some("failed to start new session".into()),
                    notice: Some(String::new()),
                    ..Default::default()
                }));
                let commit = StreamCommit {
                    kind: EntryKind::Error,
                    text: e,
                    phase: Phase::Start,
                    source: Source::System,
                    message_id: Some(crate::util::message_id()),
                    ..Default::default()
                };
                self.remember_local(commit.clone());
                self.footer.append(commit);
            }
        }
        self.after_turn();
    }

    pub(super) fn render_prompt_error(&mut self, prompt: &RunPrompt, error: String) {
        if self.done {
            return;
        }
        let commit = StreamCommit {
            kind: EntryKind::Error,
            text: error,
            phase: Phase::Start,
            source: Source::System,
            message_id: prompt.message_id.clone(),
            ..Default::default()
        };
        self.remember_local(commit.clone());
        self.footer.append(commit);
    }

    pub(super) fn check_shell(&mut self) {
        // The terminal SSE event (`session.shell.ended`) is the authoritative completion
        // signal: it carries the final output and arrives even when the blocking POST reply
        // is late or discarded. `Msg::ShellSent` remains the fallback when SSE is missed.
        let resolved = self
            .transport
            .as_ref()
            .and_then(|t| t.shell_wait.as_ref())
            .is_some_and(|w| w.resolved);
        if !resolved {
            return;
        }
        if !self.active.as_ref().is_some_and(|a| a.prompt.shell) {
            return;
        }
        // Mark the shell turn done here so a lost/stale POST reply cannot leave it Running.
        if let Some(a) = self.active.as_mut() {
            a.done = true;
        }
        if let Some(t) = self.transport.as_mut() {
            t.shell_wait = None;
        }
        self.finish_turn();
    }
}

mod turn;
use turn::TurnContext;

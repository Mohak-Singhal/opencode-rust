//! Dispatch of internal runtime messages.

use super::boot::resolve_theme;
use super::{HydrateMode, Msg, Runtime, SHELL_OUTPUT_GRACE};
use crate::mini::footer::FooterEvent;
use crate::mini::transport::blocker_status;
use crate::mini::types::{EntryKind, FooterPatch, FooterPhase, Phase, Source, StreamCommit};
use crate::mini::variant::resolve_variant;
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use serde_json::Value;
use std::time::{Duration, Instant};

impl Runtime {
    pub(super) fn on_msg(&mut self, m: Msg) {
        if let Some(t) = self.trace.as_mut() {
            if let Msg::SseEvent(_, ev) = &m {
                t.write(
                    "recv.event",
                    serde_json::to_value(ev.as_ref()).unwrap_or(Value::Null),
                );
            }
            let text = format!("{m:?}");
            let short: String = text.chars().take(400).collect();
            t.write("recv.msg", Value::String(short));
        }
        match m {
            Msg::Session(Ok(r)) => self.on_session(r),
            Msg::Session(Err(e)) => {
                self.resolving = false;
                self.fatal = Some(e);
                self.footer.close();
            }
            Msg::SessionInfo {
                first,
                history,
                model,
                variant,
            } => {
                self.history = history.clone();
                self.shown = !first;
                if self.model.is_none() {
                    self.model = model;
                }
                let saved = self.model.as_ref().and_then(|m| self.saved_variant(m));
                self.variant = resolve_variant(
                    self.variant.as_deref(),
                    variant.as_deref(),
                    saved.as_deref(),
                    &[],
                );
                self.session_variant = self.variant.clone();
                self.footer.event(FooterEvent::History(history));
                self.footer.event(FooterEvent::First(first));
                self.reset_for_replay();
                self.after_session();
            }
            Msg::NewSession(r) => self.on_new_session(r),
            Msg::Catalog {
                agents,
                references,
                commands,
            } => {
                self.footer.event(FooterEvent::Catalog {
                    agents,
                    references,
                    commands: Some(commands),
                });
            }
            Msg::Models(providers) => {
                self.providers = providers;
                let model = self.model.clone().or(self.default_model.clone());
                self.variants = self.variants_for(model.as_ref());
                if let Some(m) = &model {
                    let saved = self.saved_variant(m);
                    self.variant = resolve_variant(
                        self.requested_model().and_then(|r| r.1).as_deref(),
                        self.variant.as_deref().or(self.session_variant.as_deref()),
                        saved.as_deref(),
                        &self.variants,
                    );
                } else if self
                    .variant
                    .as_ref()
                    .is_some_and(|v| !self.variants.contains(v))
                {
                    self.variant = None;
                }
                if let Some(t) = self.transport.as_mut() {
                    for p in &self.providers {
                        for (id, m) in &p.models {
                            if let Some(c) = m.context {
                                t.context_limits.insert(format!("{}\u{0}{id}", p.id), c);
                            }
                        }
                    }
                }
                self.footer
                    .event(FooterEvent::Models(self.providers.clone()));
                self.model_events();
            }
            Msg::DefaultModel(m) => {
                if self.model.is_some() {
                    return;
                }
                self.default_model = m.clone();
                self.variants = self.variants_for(m.as_ref());
                if let Some(m) = &m {
                    let saved = self.saved_variant(m);
                    self.variant = resolve_variant(
                        None,
                        self.variant.as_deref(),
                        saved.as_deref(),
                        &self.variants,
                    );
                    if self.variant.is_some() {
                        self.model = Some(m.clone());
                    }
                }
                self.model_events();
            }
            Msg::Connected(g) if g == self.generation => self.hydrate(HydrateMode::Connect),
            Msg::Connected(_) => {}
            Msg::SseEvent(g, ev) if g == self.generation => self.on_event(*ev),
            Msg::SseEvent(..) => {}
            Msg::Disconnected(g) if g == self.generation => {
                if let Some(t) = self.transport.as_mut() {
                    t.connected = false;
                }
                if self.done {
                    return;
                }
                self.footer.event(FooterEvent::Patch(FooterPatch {
                    phase: Some(FooterPhase::Running),
                    status: Some("reconnecting".into()),
                    notice: Some(String::new()),
                    ..Default::default()
                }));
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = tx.send(Msg::Disconnected(u64::MAX));
                });
            }
            Msg::Disconnected(u64::MAX) => {
                if !self.done && self.transport.is_some() {
                    self.connect();
                }
            }
            Msg::Disconnected(..) => {}
            Msg::Hydrated(g, mode, r) if g == self.generation => match *r {
                Ok(h) => self.on_hydrated(mode, h),
                Err(_) => {
                    self.hydrating = false;
                    self.replaying = false;
                    if mode == HydrateMode::Connect {
                        self.connect();
                    }
                }
            },
            Msg::Hydrated(..) => {}
            Msg::Admitted(item) => {
                if let Some(t) = self.transport.as_mut() {
                    t.merge_pending(&item);
                }
                self.apply_outs();
            }
            Msg::TurnSettled { token, messages } => {
                if self.active.as_ref().is_none_or(|a| a.token != token) {
                    return;
                }
                if let Ok(m) = messages {
                    self.render_settled(m);
                }
                let (terminal, message_id, rendered) = self
                    .transport
                    .as_mut()
                    .and_then(|t| t.wait.take())
                    .map(|w| (w.terminal_error, w.failure_message_id, w.failure_rendered))
                    .unwrap_or((None, String::new(), true));
                if let Some(e) = terminal
                    && !rendered
                {
                    self.footer.append(StreamCommit {
                        kind: EntryKind::Error,
                        source: Source::System,
                        text: e,
                        phase: Phase::Start,
                        message_id: Some(message_id),
                        ..Default::default()
                    });
                }
                self.finish_turn();
            }
            Msg::TurnFailed { token, error } => {
                if self.active.as_ref().is_none_or(|a| a.token != token) {
                    return;
                }
                if let Some(t) = self.transport.as_mut() {
                    t.wait = None;
                }
                let prompt = self
                    .active
                    .as_ref()
                    .map(|a| a.prompt.clone())
                    .unwrap_or_default();
                self.render_prompt_error(&prompt, error);
                self.finish_turn();
            }
            Msg::CommandSent { token, error } => {
                if self.active.as_ref().is_none_or(|a| a.token != token) {
                    return;
                }
                if let Some(e) = error {
                    let prompt = self
                        .active
                        .as_ref()
                        .map(|a| a.prompt.clone())
                        .unwrap_or_default();
                    self.render_prompt_error(&prompt, e);
                }
                self.finish_turn();
            }
            Msg::ShellSent { token, error } => {
                if self.active.as_ref().is_none_or(|a| a.token != token) {
                    // A reply for a turn that already ended (stale) is ignored. The shell
                    // turn now also completes from the terminal `session.shell.ended` event,
                    // so a discarded reply can no longer leave the turn Running.
                    return;
                }
                if let Some(e) = error {
                    if let Some(t) = self.transport.as_mut() {
                        t.shell_wait = None;
                    }
                    let prompt = self
                        .active
                        .as_ref()
                        .map(|a| a.prompt.clone())
                        .unwrap_or_default();
                    self.render_prompt_error(&prompt, e);
                    self.finish_turn();
                    return;
                }
                if let Some(a) = self.active.as_mut() {
                    a.done = true;
                    a.shell_deadline = Some(Instant::now() + SHELL_OUTPUT_GRACE);
                }
                self.check_shell();
            }
            Msg::QueueAdmitted { error } => {
                self.admissions_inflight = self.admissions_inflight.saturating_sub(1);
                if let Some((p, e)) = error {
                    self.render_prompt_error(&p, e);
                }
            }
            Msg::Settled { messages } => {
                if let Ok(m) = messages {
                    self.render_settled(m);
                }
                self.settling = false;
                self.after_turn();
            }
            Msg::Interrupted { epoch, ok } => {
                if ok
                    && let Some(t) = self.transport.as_mut()
                    && t.execution_epoch == epoch
                {
                    let status = blocker_status(&t.view).to_string();
                    t.paint_idle(&status);
                }
                self.apply_outs();
            }
            Msg::Files { query, files } => self.footer.files_found(&query, files),
            Msg::Job(r) => {
                if let Some(t) = self.transport.as_mut() {
                    t.subagent_result(r);
                }
                self.apply_outs();
            }
            Msg::Editor(r) => self.footer.editor_result(r),
            Msg::SettingsSaved(Ok(s)) => {
                let mono_changed = s.mono != self.settings.mono;
                self.settings = s.clone();
                let theme = mono_changed.then(|| {
                    resolve_theme(&self.config, &self.directory, self.colors.as_ref(), s.mono).0
                });
                if mono_changed {
                    let mut out = std::io::stdout();
                    if s.mono && self.kitty {
                        let _ = execute!(out, PopKeyboardEnhancementFlags);
                    } else if !s.mono && self.kitty {
                        let _ = execute!(
                            out,
                            PushKeyboardEnhancementFlags(
                                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                            )
                        );
                    }
                }
                // The transport keeps the thinking/tools settings it was created with (upstream reads them
                // once per session transport).
                self.footer.settings_saved(s, theme);
            }
            Msg::SettingsSaved(Err(_)) => self.footer.settings_failed(),
            Msg::PermissionFailed => {}
            Msg::FormFailed(e) => {
                let _ = e;
            }
            Msg::FormSettled {
                session_id,
                form_id,
            } => {
                if let Some(t) = self.transport.as_mut() {
                    t.settle_form(&session_id, &form_id);
                }
                self.apply_outs();
            }
            Msg::QueuedActionFailed(text) => self.footer.set_notice(text),
        }
    }
}

//! Footer events and patches, the scrollback commit queue, lifecycle (close, destroy, exit), and notices.

use super::{
    Footer, FooterAction, FooterEvent, NOTICE_DURATION, coalesce_progress_commit, tool_transcript,
};
use crate::mini::blocker::{FormBody, PermissionBody};
use crate::mini::scrollback::{ScrollbackStream, Sink};
use crate::mini::types::{FooterPatch, FooterPhase, FooterState, FooterView, StreamCommit};
use crate::mini::variant::model_info;

impl Footer {
    pub fn event(&mut self, next: FooterEvent) {
        match next {
            FooterEvent::History(h) => {
                self.composer.set_history(&h);
            }
            FooterEvent::Agent(a) => self.selected_agent = a,
            FooterEvent::Model { label, selection } => {
                self.current_model = selection;
                self.patch(FooterPatch {
                    model: Some(label),
                    ..Default::default()
                });
            }
            FooterEvent::TurnDuration(duration) => {
                self.finish_startup();
                let agent = self
                    .turn_agent
                    .take()
                    .unwrap_or_else(|| self.current_agent());
                if !self.settings.turn_summary {
                    return;
                }
                let model = match &self.current_model {
                    Some(m) => model_info(self.providers.as_deref(), m).1,
                    None => self.state.model.clone(),
                };
                self.flush_queue();
                self.pending_summary.push((agent, model, duration));
            }
            FooterEvent::Catalog {
                agents,
                references,
                commands,
            } => {
                if self.destroyed {
                    return;
                }
                self.agents = agents;
                self.references = references;
                if commands.is_some() {
                    self.commands = commands;
                }
            }
            FooterEvent::Models(p) => {
                if !self.destroyed {
                    self.providers = Some(p);
                }
            }
            FooterEvent::Variants { variants, current } => {
                if !self.destroyed {
                    self.variants = variants;
                    self.current_variant = current;
                }
            }
            FooterEvent::QueuedPrompts(p) => {
                if !self.destroyed {
                    self.queued = p;
                }
            }
            FooterEvent::First(first) => self.patch(FooterPatch {
                first: Some(first),
                ..Default::default()
            }),
            FooterEvent::TurnSend => {
                self.turn_agent = Some(self.current_agent());
                self.interrupt_deadline = None;
                self.exit_deadline = None;
                self.notice_deadline = None;
                self.patch(FooterPatch {
                    phase: Some(FooterPhase::Running),
                    status: Some("sending prompt".into()),
                    notice: Some(String::new()),
                    interrupt: Some(0),
                    exit: Some(0),
                    ..Default::default()
                });
            }
            FooterEvent::TurnIdle => {
                self.notice_deadline = None;
                self.patch(FooterPatch {
                    phase: Some(FooterPhase::Idle),
                    status: Some(String::new()),
                    notice: Some(String::new()),
                    ..Default::default()
                });
            }
            FooterEvent::Patch(mut p) => {
                if p.status.is_some() {
                    self.notice_deadline = None;
                    p.notice = Some(String::new());
                }
                self.patch(p);
            }
            FooterEvent::Subagent(s) => {
                if self.destroyed {
                    return;
                }
                self.subagent = s;
                self.sync_routes();
                self.apply_height();
            }
            FooterEvent::View(v) => self.present(v),
        }
    }

    pub(super) fn patch(&mut self, next: FooterPatch) {
        if self.destroyed {
            return;
        }
        let prev = self.state.clone();
        let mut state = FooterState {
            phase: next.phase.unwrap_or(prev.phase),
            status: next.status.unwrap_or(prev.status.clone()),
            notice: next.notice.unwrap_or(prev.notice.clone()),
            model: next.model.unwrap_or(prev.model.clone()),
            usage: match next.usage {
                Some(u) => u,
                None => prev.usage.clone(),
            },
            first: next.first.unwrap_or(prev.first),
            interrupt: next.interrupt.unwrap_or(prev.interrupt),
            exit: next.exit.unwrap_or(prev.exit),
        };
        if state.phase == FooterPhase::Idle {
            state.interrupt = 0;
        }
        if prev.phase != state.phase {
            self.busy_since = (state.phase == FooterPhase::Running).then_some(self.now);
        }
        let was_running = prev.phase == FooterPhase::Running;
        self.state = state;
        if was_running && self.state.phase == FooterPhase::Idle {
            self.flush_queue();
            self.pending_complete = true;
        }
    }

    fn present(&mut self, view: FooterView) {
        if self.destroyed {
            return;
        }
        if !matches!(view, FooterView::Prompt) {
            self.finish_startup();
        }
        match &view {
            FooterView::Permission(p) => {
                if self
                    .permission
                    .as_ref()
                    .is_none_or(|b| b.request_id() != p.request.id)
                {
                    self.permission = Some(PermissionBody::new(p));
                }
            }
            FooterView::Form(f) => {
                if self.form.as_ref().is_none_or(|b| b.form_id() != f.form.id) {
                    self.form = Some(FormBody::new(f));
                }
            }
            FooterView::Prompt => {}
        }
        self.view = view;
        self.composer.view_changed(&self.prompt_view());
        self.sync_routes();
        self.apply_height();
    }

    /// `append(commit)`.
    pub fn append(&mut self, commit: StreamCommit) {
        if self.destroyed {
            return;
        }
        self.finish_startup();
        if !self.settings.tools && tool_transcript(&commit) {
            return;
        }
        if let Some(last) = self.queue.last()
            && let Some(merged) = coalesce_progress_commit(last, &commit)
        {
            *self.queue.last_mut().expect("queue.last() was Some above") = merged;
            return;
        }
        self.queue.push(commit);
    }

    fn flush_queue(&mut self) {
        let batch = std::mem::take(&mut self.queue);
        self.flushed.extend(batch);
    }

    /// Drain everything pending into the renderer (`flush()` + the queued writer tasks): the entry
    /// splash, scrollback commits, a turn summary and the completion of the active entry.
    pub fn drain(&mut self, sink: &mut dyn Sink) {
        if self.destroyed {
            self.queue.clear();
            return;
        }
        for c in self.splash.drain(..) {
            sink.commit(c);
        }
        self.flush_queue();
        for c in std::mem::take(&mut self.flushed) {
            self.scrollback.append(sink, c);
        }
        for (agent, model, duration) in std::mem::take(&mut self.pending_summary) {
            self.scrollback
                .write_turn_summary(sink, &agent, &model, &duration);
        }
        if std::mem::take(&mut self.pending_complete) {
            self.scrollback.complete(sink, false);
        }
    }

    /// `idle()`: like [`Footer::drain`] and completes the active entry when idle.
    pub fn idle(&mut self, sink: &mut dyn Sink) {
        self.drain(sink);
        if self.state.phase == FooterPhase::Idle {
            self.scrollback.complete(sink, false);
        }
    }

    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty()
            || !self.flushed.is_empty()
            || !self.splash.is_empty()
            || !self.pending_summary.is_empty()
            || self.pending_complete
    }

    /// `resetForReplay(wrote)`.
    pub fn reset_for_replay(&mut self, wrote: bool) {
        if self.destroyed {
            return;
        }
        self.finish_startup();
        self.scrollback.destroy();
        self.scrollback = ScrollbackStream::new(
            self.theme.clone(),
            wrote,
            self.settings.mono,
            self.settings.shell_output,
            self.scrollback.image_preview,
        );
    }

    pub fn close(&mut self) {
        if self.closed {
            return;
        }
        self.finish_startup();
        self.flush_queue();
        self.closed = true;
        self.actions.push(FooterAction::Close);
    }

    pub fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.flush_queue();
        self.destroyed = true;
        if !self.closed {
            self.closed = true;
            self.actions.push(FooterAction::Close);
        }
        self.scrollback.destroy();
    }

    /// `requestExit()` (SIGINT).
    pub fn request_exit(&mut self) -> bool {
        if self.prompt_active()
            || matches!(self.view, FooterView::Permission(_) | FooterView::Form(_))
            || self.base_bindings_enabled()
        {
            let active = self.prompt_active();
            let mut c = std::mem::take(&mut self.composer);
            let r = c.request_exit(self, active);
            self.composer = c;
            return r;
        }
        self.handle_exit()
    }

    pub fn set_notice(&mut self, text: String) {
        self.notice_deadline = None;
        let empty = text.is_empty();
        self.patch(FooterPatch {
            notice: Some(text),
            ..Default::default()
        });
        if !empty {
            self.notice_deadline = Some(self.now + NOTICE_DURATION);
        }
    }
}

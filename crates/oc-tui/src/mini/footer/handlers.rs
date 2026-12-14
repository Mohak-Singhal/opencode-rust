//! Host-facing handlers: input clear, interrupt, exit, prompt submission, model/agent selection, settings, and the tick timer.

use super::{Footer, FooterAction};
use crate::mini::theme::RunTheme;
use crate::mini::types::{FooterPatch, FooterPhase, MiniSettings, ModelSel, RunPrompt};
use std::time::{Duration, Instant};

impl Footer {
    pub(super) fn handle_input_clear(&mut self) {
        self.interrupt_deadline = None;
        self.exit_deadline = None;
        if self.state.interrupt == 0 && self.state.exit == 0 {
            return;
        }
        self.patch(FooterPatch {
            interrupt: Some(0),
            exit: Some(0),
            ..Default::default()
        });
    }

    /// `handleInterrupt` (two-press).
    pub(super) fn handle_interrupt(&mut self) -> bool {
        if self.is_closed() || self.state.phase != FooterPhase::Running {
            return false;
        }
        let next = self.state.interrupt + 1;
        self.patch(FooterPatch {
            interrupt: Some(next),
            ..Default::default()
        });
        if next < 2 {
            self.interrupt_deadline = Some(self.now + Duration::from_millis(5000));
            return true;
        }
        self.interrupt_deadline = None;
        self.patch(FooterPatch {
            interrupt: Some(0),
            ..Default::default()
        });
        self.set_notice("interrupting".into());
        self.actions.push(FooterAction::Interrupt);
        true
    }

    /// `handleExit` (two-press).
    pub(super) fn handle_exit(&mut self) -> bool {
        if self.is_closed() {
            return true;
        }
        self.interrupt_deadline = None;
        let next = self.state.exit + 1;
        self.patch(FooterPatch {
            exit: Some(next),
            interrupt: Some(0),
            ..Default::default()
        });
        if next < 2 {
            self.exit_deadline = Some(self.now + Duration::from_millis(5000));
            return true;
        }
        self.exit_deadline = None;
        self.patch(FooterPatch {
            exit: Some(0),
            status: Some("exiting".into()),
            ..Default::default()
        });
        self.close();
        true
    }

    pub(super) fn handle_prompt(&mut self, input: RunPrompt) -> bool {
        if self.is_closed() {
            return false;
        }
        if self.state.first {
            self.patch(FooterPatch {
                first: Some(false),
                ..Default::default()
            });
        }
        self.actions.push(FooterAction::Prompt(input));
        true
    }

    /// Selection result of a model/variant change (`applySelectionResult`).
    pub fn apply_selection(
        &mut self,
        variants: Option<Vec<String>>,
        variant: Option<Option<String>>,
        model_label: Option<String>,
        status: Option<String>,
    ) {
        if let Some(v) = variants {
            self.variants = v;
        }
        if let Some(v) = variant {
            self.current_variant = v;
        }
        if let Some(l) = model_label {
            self.patch(FooterPatch {
                model: Some(l),
                ..Default::default()
            });
        }
        if let Some(s) = status {
            self.set_notice(s);
        }
    }

    /// `handleCycle` result: `None` → "no variants available".
    pub fn cycle_result(&mut self, result: Option<(Option<String>, String, Option<String>)>) {
        match result {
            None => self.set_notice("no variants available".into()),
            Some((variant, label, status)) => {
                let had_status = status.is_some();
                self.apply_selection(None, Some(variant), Some(label), status);
                if !had_status {
                    self.set_notice("variant updated".into());
                }
            }
        }
    }

    pub(super) fn handle_model_select(&mut self, model: ModelSel) {
        if self.is_closed() {
            return;
        }
        let previous = self.current_model.clone();
        if previous.as_ref() != Some(&model) {
            self.current_variant = None;
        }
        self.current_model = Some(model.clone());
        self.actions.push(FooterAction::ModelSelect(model));
    }

    pub(super) fn handle_agent_select(&mut self, agent: String) {
        if self.is_closed() || self.current_agent_id().as_deref() == Some(agent.as_str()) {
            return;
        }
        self.selected_agent = Some(agent.clone());
        self.actions.push(FooterAction::AgentSelect(agent));
        let name = self.current_agent();
        self.set_notice(format!("agent {name}"));
    }

    /// Mini settings were saved: apply them (`handleMiniSettingChange`).
    pub fn settings_saved(&mut self, settings: MiniSettings, theme: Option<RunTheme>) {
        if let Some(p) = self.panel.as_mut() {
            p.saving = None;
        }
        if self.is_closed() {
            return;
        }
        let mono_changed = settings.mono != self.settings.mono;
        self.settings = settings;
        self.scrollback.shell_output = self.settings.shell_output;
        if mono_changed {
            self.scrollback.mono = self.settings.mono;
            if let Some(t) = theme {
                self.theme = t.clone();
                self.scrollback.set_theme(t);
            }
        }
        self.set_notice("settings updated".into());
    }

    pub fn settings_failed(&mut self) {
        if let Some(p) = self.panel.as_mut() {
            p.saving = None;
        }
        self.set_notice("failed to save settings".into());
    }

    pub fn set_theme(&mut self, theme: RunTheme) {
        if theme == self.theme {
            return;
        }
        self.theme = theme.clone();
        self.scrollback.set_theme(theme);
    }

    /// Timers (notice, two-press windows, leader timeout, startup).
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
        if self.notice_deadline.is_some_and(|d| now >= d) {
            self.notice_deadline = None;
            self.patch(FooterPatch {
                notice: Some(String::new()),
                ..Default::default()
            });
        }
        if self.interrupt_deadline.is_some_and(|d| now >= d) {
            self.interrupt_deadline = None;
            if self.state.phase == FooterPhase::Running {
                self.patch(FooterPatch {
                    interrupt: Some(0),
                    ..Default::default()
                });
            }
        }
        if self.exit_deadline.is_some_and(|d| now >= d) {
            self.exit_deadline = None;
            if !self.is_closed() {
                self.patch(FooterPatch {
                    exit: Some(0),
                    ..Default::default()
                });
            }
        }
        if self.pending_at.is_some_and(|t| {
            now.duration_since(t) >= Duration::from_millis(self.keys.leader_timeout_ms)
        }) {
            self.pending.clear();
            self.pending_at = None;
        }
        if self.startup_due(now) {
            self.finish_startup();
        }
    }

    /// The next instant a timer or animation needs a frame.
    pub fn next_wake(&self) -> Option<Instant> {
        let mut t: Vec<Instant> = [
            self.notice_deadline,
            self.interrupt_deadline,
            self.exit_deadline,
        ]
        .into_iter()
        .flatten()
        .collect();
        if let Some(p) = self.pending_at {
            t.push(p + Duration::from_millis(self.keys.leader_timeout_ms));
        }
        if self.startup.is_some() {
            t.push(self.now + Duration::from_millis(40));
        }
        if self.state.phase == FooterPhase::Running && self.animations {
            t.push(self.now + Duration::from_millis(40));
        }
        t.into_iter().min()
    }
}

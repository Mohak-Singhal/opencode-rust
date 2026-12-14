//! Key routing: keymap matching, footer commands, input commands, unbound keys, and paste.

use super::{Footer, FooterAction};
use crate::keymap::{Match, Stroke};
use crate::mini::blocker::FormOutcome;
use crate::mini::panels::{self, PanelAction, PanelOutcome};
use crate::mini::types::{
    Delivery, FooterPhase, FooterView, PromptRoute, QueuedPromptAction, SubagentStatus, SubagentTab,
};
use std::time::Instant;

impl Footer {
    pub(super) fn matches(&self, id: &str, s: &Stroke) -> Match {
        let mut seq = self.pending.clone();
        seq.push(s.clone());
        self.keys.match_command(id, &seq)
    }

    /// Handle a key stroke.
    pub fn key(&mut self, s: Stroke, now: Instant) {
        self.now = now;
        if self.is_closed() {
            return;
        }
        // Leader / multi-stroke sequences: collect while any command has a prefix match.
        let ids = self.active_commands();
        let mut prefix = false;
        let mut full: Vec<String> = Vec::new();
        for id in &ids {
            match self.matches(id, &s) {
                Match::Full => full.push(id.clone()),
                Match::Prefix => prefix = true,
                Match::None => {}
            }
        }
        if full.is_empty() && prefix {
            self.pending.push(s);
            self.pending_at = Some(now);
            return;
        }
        let had_pending = !self.pending.is_empty();
        self.pending.clear();
        self.pending_at = None;
        for id in &full {
            if self.run_command(id) {
                self.after_input();
                return;
            }
        }
        if had_pending {
            return;
        }
        self.unbound_key(&s);
        self.after_input();
    }

    /// Commands of the enabled keymap layers, highest priority first.
    fn active_commands(&self) -> Vec<String> {
        let mut v: Vec<&str> = Vec::new();
        let prompt = self.prompt_active();
        let visible = self.composer.visible();
        let composer_route =
            matches!(self.view, FooterView::Prompt) && self.route == PromptRoute::Composer;
        // Priority 1 layers.
        if self.route == PromptRoute::QueuedMenu && matches!(self.view, FooterView::Prompt) {
            v.extend(["queued_prompt.undo", "queued_prompt.delete"]);
        }
        if self.inspecting()
            && self
                .selected_tab()
                .is_some_and(|t| t.status == SubagentStatus::Running)
        {
            v.push("composer.subagent.interrupt");
        }
        if prompt && (!visible || self.composer.mode == super::super::prompt::MenuMode::Slash) {
            v.push("prompt.queue");
        }
        if prompt && !visible {
            v.extend([
                "prompt.editor",
                "prompt.history.previous",
                "prompt.history.next",
            ]);
        }
        // Priority 0 layers, latest registered first.
        if prompt && visible {
            v.extend([
                "prompt.autocomplete.prev",
                "prompt.autocomplete.next",
                "prompt.autocomplete.hide",
                "prompt.autocomplete.select",
                "prompt.autocomplete.complete",
            ]);
        }
        if prompt {
            v.extend(["prompt.paste", "session.interrupt"]);
        }
        if self.base_bindings_enabled() {
            v.push("prompt.clear");
        }
        if composer_route && !self.queued.is_empty() {
            v.push("session.queued_prompts");
        }
        if composer_route && !self.subagent.tabs.is_empty() {
            v.push("session.child.first");
        }
        if composer_route && !visible {
            v.extend(["command.palette.show", "variant.cycle"]);
        }
        v.push("app.clear");
        if prompt {
            v.extend([
                "input.submit",
                "input.newline",
                "input.move.left",
                "input.move.right",
                "input.move.up",
                "input.move.down",
                "input.line.home",
                "input.line.end",
                "input.visual.line.home",
                "input.visual.line.end",
                "input.buffer.home",
                "input.buffer.end",
                "input.delete.line",
                "input.delete.to.line.end",
                "input.delete.to.line.start",
                "input.backspace",
                "input.delete",
                "input.undo",
                "input.redo",
                "input.word.forward",
                "input.word.backward",
                "input.delete.word.forward",
                "input.delete.word.backward",
            ]);
        }
        v.into_iter().map(String::from).collect()
    }

    pub(super) fn selected_tab(&self) -> Option<&SubagentTab> {
        match &self.route {
            PromptRoute::Subagent(id) => self.subagent.tabs.iter().find(|t| &t.session_id == id),
            _ => None,
        }
    }

    /// Run a command; false lets the key fall through to the next binding.
    fn run_command(&mut self, id: &str) -> bool {
        let w = self.term_width;
        match id {
            "app.clear" => {
                self.actions.push(FooterAction::ClearScreen);
                true
            }
            "command.palette.show" => {
                self.open_route(PromptRoute::Command);
                true
            }
            "variant.cycle" => {
                self.actions.push(FooterAction::CycleVariant);
                true
            }
            "session.child.first" => {
                if !self.subagent.tabs.is_empty() {
                    self.open_route(PromptRoute::SubagentMenu);
                }
                true
            }
            "session.queued_prompts" => {
                if !self.queued.is_empty() {
                    self.open_route(PromptRoute::QueuedMenu);
                }
                true
            }
            "composer.subagent.interrupt" => {
                if let Some(t) = self.selected_tab()
                    && t.status == SubagentStatus::Running
                {
                    let id = t.session_id.clone();
                    self.actions.push(FooterAction::SubagentInterrupt(id));
                }
                true
            }
            "queued_prompt.undo" | "queued_prompt.delete" => {
                let d = self.panel_data();
                let Some(item) = self
                    .panel
                    .as_ref()
                    .and_then(|p| p.items(&d).get(p.menu.selected as usize).cloned())
                else {
                    return false;
                };
                let PanelAction::PickQueued(q) = item.action else {
                    return false;
                };
                if id == "queued_prompt.delete" {
                    self.actions.push(FooterAction::QueuedAction(
                        QueuedPromptAction::Cancel,
                        q.message_id,
                    ));
                } else {
                    let current = self.composer.current();
                    if current.shell && !current.text.is_empty() {
                        self.set_notice("leave shell mode before undoing a queued prompt".into());
                        return true;
                    }
                    self.actions.push(FooterAction::QueuedAction(
                        QueuedPromptAction::Cancel,
                        q.message_id.clone(),
                    ));
                    self.close_panel();
                    let merged = super::super::prompt_shared::prompt_append(&current, &q.prompt);
                    self.composer.replace_prompt(&merged);
                }
                true
            }
            "prompt.clear" => {
                let active = self.prompt_active();
                let mut c = std::mem::take(&mut self.composer);
                let r = c.request_exit(self, active);
                self.composer = c;
                r
            }
            "prompt.paste" => {
                self.actions.push(FooterAction::Paste);
                true
            }
            "session.interrupt" => self.handle_interrupt(),
            "prompt.queue" => {
                self.with_composer(|c, f| c.on_submit(f, w, Delivery::Queue));
                true
            }
            "prompt.editor" => {
                self.with_composer(|c, f| c.open_editor(f, None));
                true
            }
            "prompt.history.previous" => self.composer.history_command(-1),
            "prompt.history.next" => self.composer.history_command(1),
            "prompt.autocomplete.prev" => {
                let mut c = std::mem::take(&mut self.composer);
                c.menu_move(self, w, -1);
                self.composer = c;
                true
            }
            "prompt.autocomplete.next" => {
                let mut c = std::mem::take(&mut self.composer);
                c.menu_move(self, w, 1);
                self.composer = c;
                true
            }
            "prompt.autocomplete.hide" => {
                self.composer.autocomplete_hide();
                true
            }
            "prompt.autocomplete.select" => {
                self.with_composer(|c, f| c.autocomplete_select(f, w, false));
                true
            }
            "prompt.autocomplete.complete" => {
                self.with_composer(|c, f| c.autocomplete_select(f, w, true));
                true
            }
            "input.submit" => {
                self.with_composer(|c, f| c.on_submit(f, w, Delivery::Steer));
                true
            }
            other if other.starts_with("input.") => {
                self.input_command(other);
                true
            }
            _ => false,
        }
    }

    fn input_command(&mut self, id: &str) {
        let width = self.composer.width;
        let a = &mut self.composer.area;
        let before = a.plain_text().to_string();
        match id {
            "input.newline" => a.newline(),
            "input.move.left" => a.move_left(),
            "input.move.right" => a.move_right(),
            "input.move.up" => {
                a.move_up(width);
            }
            "input.move.down" => {
                a.move_down(width);
            }
            "input.line.home" => a.line_home(),
            "input.line.end" => a.line_end(),
            "input.visual.line.home" => a.visual_home(width),
            "input.visual.line.end" => a.visual_end(width),
            "input.buffer.home" => a.buffer_home(),
            "input.buffer.end" => a.buffer_end(),
            "input.delete.line" => a.delete_line(),
            "input.delete.to.line.end" => a.delete_to_line_end(),
            "input.delete.to.line.start" => a.delete_to_line_start(),
            "input.backspace" => {
                if self.composer.shell && a.cursor_offset() == 0 {
                    self.composer.leave_shell(true);
                    return;
                }
                a.delete_char_backward();
            }
            "input.delete" => a.delete_char(),
            "input.undo" => a.undo(),
            "input.redo" => a.redo(),
            "input.word.forward" => a.word_forward(),
            "input.word.backward" => a.word_backward(),
            "input.delete.word.forward" => a.delete_word_forward(),
            "input.delete.word.backward" => a.delete_word_backward(),
            _ => {}
        }
        if self.composer.area.plain_text() != before {
            self.with_composer(|c, f| c.content_changed(f));
        } else {
            // Cursor moves can close the mention menu.
            self.with_composer(|c, f| {
                if c.visible() {
                    c.refresh(f);
                }
            });
        }
    }

    /// Keys no command claimed: blocker bodies, panels, the inspector, or text input.
    fn unbound_key(&mut self, s: &Stroke) {
        match &self.view {
            FooterView::Permission(p) => {
                let p = p.clone();
                let directory = self.directory.clone();
                if let Some(body) = self.permission.as_mut()
                    && let Some(reply) = body.key(
                        s,
                        &p,
                        Some(&directory),
                        self.settings.mono,
                        self.term_width,
                        self.height,
                    )
                {
                    self.actions.push(FooterAction::PermissionReply(reply));
                }
                return;
            }
            FooterView::Form(f) => {
                let f = f.clone();
                if let Some(body) = self.form.as_mut() {
                    match body.key(s, &f, self.term_width) {
                        FormOutcome::Reply(r) => self.actions.push(FooterAction::FormReply(r)),
                        FormOutcome::Cancel => self.actions.push(FooterAction::FormCancel {
                            session_id: f.form.session_id.clone(),
                            form_id: f.form.id.clone(),
                            location: f.location.clone(),
                        }),
                        FormOutcome::None => {}
                    }
                }
                return;
            }
            FooterView::Prompt => {}
        }
        if self.panel.is_some() {
            let d = self.panel_data();
            let th = self.term_height;
            let mut panel = self.panel.take().expect("panel checked is_some above");
            let out = panel.key(&d, th, s);
            self.panel = Some(panel);
            match out {
                PanelOutcome::None => {}
                PanelOutcome::Close => self.close_panel(),
                PanelOutcome::Select(a) => self.panel_select(a),
                PanelOutcome::Change(PanelAction::Setting(key), dir) => {
                    if self.panel.as_ref().is_some_and(|p| p.saving.is_some()) {
                        return;
                    }
                    if let Some(change) = panels::setting_change(key, &self.settings, dir) {
                        if let Some(p) = self.panel.as_mut() {
                            p.saving = Some(key);
                        }
                        self.actions.push(FooterAction::MiniSetting(change));
                    }
                }
                PanelOutcome::Change(..) => {}
                PanelOutcome::Undo(_) | PanelOutcome::Delete(_) => {}
            }
            if self.route == PromptRoute::SubagentMenu || self.route == PromptRoute::QueuedMenu {
                let d = self.panel_data();
                if let Some(p) = self.panel.as_ref() {
                    self.subagent_menu_rows = p.reported_rows(&d, self.term_height);
                }
                self.apply_height();
            }
            return;
        }
        if self.inspecting() {
            let name = s.name.as_str();
            if name == "escape" {
                self.open_route(PromptRoute::Composer);
            } else if name == "tab" && !s.shift {
                self.cycle_tab(1);
            } else {
                self.inspector.key(s);
            }
            return;
        }
        if !self.prompt_active() {
            return;
        }
        // Shell mode keys and `!`.
        let visible = self.composer.visible();
        if !visible {
            if s.is_char() == Some('!') && self.composer.enter_shell() {
                return;
            }
            if self.composer.shell && s.name == "escape" {
                self.composer.leave_shell(false);
                return;
            }
        }
        if s.name == "escape" && self.state.phase == FooterPhase::Idle {
            self.handle_input_clear();
            return;
        }
        // opencode-rs's own: with text in the prompt, plain Home and End move to the current line's start and end.
        if !visible
            && !self.composer.area.plain_text().is_empty()
            && matches!(s.name.as_str(), "home" | "end" | "kphome" | "kpend")
            && !(s.ctrl || s.shift || s.meta || s.super_ || s.hyper)
        {
            if s.name.ends_with("home") {
                self.composer.area.line_home();
            } else {
                self.composer.area.line_end();
            }
            return;
        }
        if let Some(c) = s.is_char() {
            self.composer.area.insert_text(&c.to_string());
            self.with_composer(|c, f| c.content_changed(f));
        }
    }

    fn after_input(&mut self) {
        if !self.destroyed {
            self.sync_routes();
            self.apply_height();
        }
    }

    /// Bracketed paste.
    pub fn paste(&mut self, text: &str) {
        if self.is_closed() {
            return;
        }
        if let Some(p) = self.panel.as_mut() {
            p.paste(text);
            return;
        }
        if let FooterView::Permission(_) = &self.view {
            if let Some(b) = self.permission.as_mut() {
                b.paste(text);
            }
            return;
        }
        if let FooterView::Form(_) = &self.view {
            if let Some(b) = self.form.as_mut() {
                b.paste(text);
            }
            return;
        }
        if !self.prompt_active() {
            return;
        }
        self.with_composer(|c, f| c.paste(f, text));
        self.with_composer(|c, f| c.content_changed(f));
        self.apply_height();
    }

    /// The editor returned.
    pub fn editor_result(&mut self, content: Result<Option<String>, ()>) {
        self.with_composer(|c, f| c.editor_result(f, content));
        self.apply_height();
    }

    pub fn files_found(&mut self, query: &str, files: Vec<String>) {
        self.composer.set_files(query, files);
        self.apply_height();
    }
}

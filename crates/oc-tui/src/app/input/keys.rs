//! Key-stroke routing: layered keymap lookup, command dispatch, and the interrupt key.

use super::{BASE, GLOBAL, INPUT};
use crate::app::{App, Route, Toast};
use crate::keymap::{Match, Stroke};
use crate::ui::dialog::{self, Outcome};
use std::time::{Duration, Instant};

impl App {
    /// Entry point for a key press.
    pub fn on_key(&mut self, s: Stroke) {
        self.dirty = true;
        // Selection keys are intercepted before all bindings (priority 101).
        if self.text_selection_key(&s) {
            return;
        }
        if self.tab_menu.is_some() && self.tab_menu_key(&s.name, s.ctrl) {
            return;
        }
        if self.dialogs.is_empty() && self.terminal_key(&s) {
            return;
        }
        // Pending sequence handling.
        if !self.pending_keys.is_empty() {
            if s.name == "escape" && !s.ctrl {
                self.pending_keys.clear();
                self.pending_deadline = None;
                return;
            }
            if s.name == "backspace" && !s.ctrl {
                self.pending_keys.pop();
                if self.pending_keys.is_empty() {
                    self.pending_deadline = None;
                }
                return;
            }
        }
        let mut seq = self.pending_keys.clone();
        seq.push(s.clone());

        // Modal dialogs.
        if !self.dialogs.is_empty() && self.pending_keys.is_empty() {
            if s.name == "tab"
                && !s.ctrl
                && let Some(d) = self
                    .dialogs
                    .last_mut()
                    .filter(|d| d.purpose == "worktree-name" || d.purpose == "new-worktree")
                && let dialog::Body::Prompt(p) = &mut d.body
                && p.busy.is_none()
            {
                p.value = super::super::workspace::random_slug();
                p.cursor = p.value.len();
                self.dirty = true;
                return;
            }
            let kb = self.keybinds.clone();
            let outcome = {
                let d = self
                    .dialogs
                    .last_mut()
                    .expect("dialogs was checked non-empty above");
                dialog::handle_key(d, &s, &kb)
            };
            if outcome != Outcome::None {
                self.dialog_outcome(outcome);
                return;
            }
        }
        // Plugin routes and a focused side panel own the keyboard (diff viewer bindings beat app.exit).
        let keyboard_owner = match self.route.clone() {
            Route::Plugin(name) => Some(name),
            _ if self.panel_has_focus() => self.active_panel().map(|p| p.name.clone()),
            _ => None,
        };
        if self.dialogs.is_empty()
            && let Some(name) = keyboard_owner
        {
            match name.as_str() {
                "diff" => match self.diff_key(&seq) {
                    Match::Full => {
                        self.pending_keys.clear();
                        self.pending_deadline = None;
                        return;
                    }
                    Match::Prefix => {
                        self.pending_keys = seq;
                        return;
                    }
                    Match::None => {
                        self.pending_keys.clear();
                        if s.name == "c" && s.ctrl {
                            self.close_diff();
                            return;
                        }
                    }
                },
                "stats" if s.name == "escape" => {
                    self.close_stats();
                    return;
                }
                _ => {}
            }
        }
        if self.pending_keys.is_empty()
            && self.dialogs.is_empty()
            && self.session_id().is_some()
            && self.composer_key(&s)
        {
            return;
        }
        if self.pending_keys.is_empty() && self.dialogs.is_empty() {
            // Autocomplete layer.
            if self.autocomplete.is_some() && self.autocomplete_key(&s) {
                return;
            }
            // Permission / form layers.
            if self.active_permission().is_some() && self.permission_key(&s) {
                return;
            }
            if self.active_form().is_some() && self.form_key(&s) {
                return;
            }
            if self.active_permission().is_none()
                && self.active_form().is_none()
                && self.location_missing().is_some()
                && self.location_missing_key(&s)
            {
                return;
            }
            // Shell mode inline keys.
            if self.editor.shell {
                if s.name == "escape" && !s.ctrl {
                    self.editor.shell = false;
                    return;
                }
                if (s.name == "c" && s.ctrl && self.editor.is_empty())
                    || (s.name == "backspace" && !s.ctrl && self.editor.cursor == 0)
                {
                    self.editor.shell = false;
                    return;
                }
            }
            // opencode-rs's own: with text in the prompt, plain Home and End move to the current line's start and end (as in
            // most editors). An empty prompt leaves them to upstream's bindings (`session.first`/`session.last`).
            if self.prompt_active()
                && !self.editor.is_empty()
                && matches!(s.name.as_str(), "home" | "end" | "kphome" | "kpend")
                && !(s.ctrl || s.shift || s.meta || s.super_ || s.hyper)
            {
                if s.name.ends_with("home") {
                    self.editor.home();
                } else {
                    self.editor.end();
                }
                return;
            }
            if s.name == "!"
                && !self.editor.shell
                && self.editor.cursor == 0
                && self.prompt_active()
                && s.is_char().is_some()
            {
                self.editor.shell = true;
                self.placeholder = rand::random_range(0..3);
                return;
            }
            // Narrow sidebar overlay (and a floating sidebar at any width).
            if (s.name == "escape" || (s.name == "c" && s.ctrl))
                && let Some(sid) = self.session_id().map(|x| x.to_string())
                && (self.views.get(&sid).is_some_and(|v| v.sidebar_float)
                    || (self.views.get(&sid).and_then(|v| v.sidebar_open) == Some(true)
                        && self.size.0 <= 120))
            {
                let view = self.view(&sid);
                view.sidebar_float = false;
                view.sidebar_open = Some(false);
                return;
            }
        }
        // Keybinding dispatch.
        let mut ids: Vec<&str> = GLOBAL.to_vec();
        if self.dialogs.is_empty() {
            ids.extend_from_slice(BASE);
            for i in 1..=10 {
                ids.push(Box::leak(
                    format!("session.tab.select.{i}").into_boxed_str(),
                ));
            }
            for i in 1..=9 {
                ids.push(Box::leak(
                    format!("session.quick_switch.{i}").into_boxed_str(),
                ));
            }
            if self.prompt_active() {
                ids.extend_from_slice(INPUT);
            }
        }
        let mut prefix = false;
        let kb = self.keybinds.clone();
        for id in ids {
            match kb.match_command(id, &seq) {
                Match::Full => {
                    if self.dispatch(id) {
                        self.pending_keys.clear();
                        self.pending_deadline = None;
                        return;
                    }
                }
                Match::Prefix => prefix = true,
                Match::None => {}
            }
        }
        if prefix {
            if self.pending_keys.is_empty() && kb.is_leader(&s) {
                // A huge `leader.timeout` from a hand-edited config never expires (instead of overflowing `Instant`).
                self.pending_deadline =
                    Instant::now().checked_add(Duration::from_millis(kb.leader_timeout_ms));
            }
            self.pending_keys = seq;
            return;
        }
        // Sequence miss: clear and fall through (typed into the focused input).
        self.pending_keys.clear();
        self.pending_deadline = None;
        // The textarea's own bindings (`defaultTextareaKeyBindings`): Home and End move to the buffer's ends. In a
        // session they belong to `session.first`/`session.last`.
        if self.dialogs.is_empty()
            && self.session_id().is_none()
            && self.prompt_active()
            && matches!(s.name.as_str(), "home" | "end")
            && !(s.ctrl || s.shift || s.meta || s.super_ || s.hyper)
        {
            if s.name == "home" {
                self.editor.buffer_home();
            } else {
                self.editor.buffer_end();
            }
            self.dirty = true;
            return;
        }
        if let Some(c) = s.is_char() {
            if !self.dialogs.is_empty() {
                return;
            }
            if self.prompt_active() {
                self.editor.insert(&c.to_string());
                self.after_edit();
            }
        }
    }

    /// Run a keybinding-dispatched command; false means "not handled, continue".
    pub(super) fn dispatch(&mut self, id: &str) -> bool {
        let w = self.prompt_width();
        if id.starts_with("input.") {
            if !self.prompt_active() {
                return false;
            }
            match id {
                "input.submit" => {
                    self.submit("steer");
                    return true;
                }
                "input.newline" => self.editor.insert("\n"),
                "input.move.left" => self.editor.left(),
                "input.move.right" => self.editor.right(),
                "input.move.up" => {
                    self.editor.up(w);
                }
                "input.move.down" => {
                    self.editor.down(w);
                }
                "input.line.home" | "input.visual.line.home" => self.editor.home(),
                "input.line.end" | "input.visual.line.end" => self.editor.end(),
                "input.buffer.home" => self.editor.buffer_home(),
                "input.buffer.end" => self.editor.buffer_end(),
                "input.delete.line" => self.editor.delete_line(),
                "input.delete.to.line.end" => self.editor.delete_to_line_end(),
                "input.delete.to.line.start" => self.editor.delete_to_line_start(),
                "input.backspace" => self.editor.backspace(),
                "input.delete" => self.editor.delete(),
                "input.undo" => self.editor.undo(),
                "input.redo" => self.editor.redo(),
                "input.word.forward" => self.editor.word_right(),
                "input.word.backward" => self.editor.word_left(),
                "input.delete.word.forward" => self.editor.delete_word_forward(),
                "input.delete.word.backward" => self.editor.delete_word_back(),
                _ => return false,
            }
            self.after_edit();
            return true;
        }
        match id {
            "prompt.history.previous" | "prompt.history.next" => {
                if !self.prompt_active() || self.autocomplete.is_some() {
                    return false;
                }
                let up = id.ends_with("previous");
                let (row, _) = self.editor.cursor_pos(w);
                let rows = self.editor.layout(w).len();
                if up {
                    if self.editor.cursor != 0 {
                        if row == 0 {
                            self.editor.buffer_home();
                        } else {
                            self.editor.up(w);
                        }
                        return true;
                    }
                } else if self.editor.cursor != self.editor.text.len() {
                    if row + 1 >= rows {
                        self.editor.buffer_end();
                    } else {
                        self.editor.down(w);
                    }
                    return true;
                }
                let text = self.editor.text.clone();
                let editor = &self.editor;
                match self
                    .history
                    .step(if up { -1 } else { 1 }, &text, || editor.info())
                {
                    Some(p) => {
                        self.editor.set(&p);
                        if up {
                            self.editor.cursor = 0;
                        }
                        true
                    }
                    None => false,
                }
            }
            "prompt.clear" => {
                if self.editor.is_empty() || !self.prompt_active() {
                    return false;
                }
                self.run_command("prompt.clear", None)
            }
            "prompt.paste" => {
                if !self.prompt_active() {
                    return false;
                }
                self.run_command("prompt.paste", None)
            }
            "prompt.queue" | "prompt.editor" | "prompt.images.view" => {
                if !self.prompt_active() {
                    return false;
                }
                self.run_command(id, None)
            }
            "app.exit" => {
                if !self.editor.is_empty() && self.prompt_active() {
                    return false;
                }
                self.quit = true;
                true
            }
            "session.child.first" => {
                if self.session_id().is_none() || !self.prompt_active() {
                    return false;
                }
                self.run_command(id, None)
            }
            "session.first" | "session.last" => {
                if self.prompt_active() && !self.editor.is_empty() {
                    return false;
                }
                self.run_command(id, None)
            }
            "session.parent" => {
                if !self.prompt_active() || !self.editor.is_empty() {
                    return false;
                }
                self.run_command(id, None)
            }
            "session.redo" => {
                if self.session().is_none_or(|s| s.revert.is_none()) {
                    return false;
                }
                self.run_command(id, None)
            }
            "session.queued_prompts" => {
                if self.queued_prompts().is_empty() {
                    return false;
                }
                self.run_command(id, None)
            }
            "session.tab.next"
            | "session.tab.previous"
            | "session.tab.close"
            | "session.tab.reopen"
            | "session.tab.next_unread"
            | "session.tab.previous_unread" => {
                if !self.config.tabs_enabled() {
                    return false;
                }
                self.run_command(id, None)
            }
            _ if id.starts_with("session.tab.select.") => {
                self.config.tabs_enabled() && self.run_command(id, None)
            }
            _ if id.starts_with("session.quick_switch.") => {
                !self.config.tabs_enabled() && self.run_command(id, None)
            }
            _ => self.run_command(id, None),
        }
    }

    pub fn interrupt_key(&mut self) -> bool {
        if !self.running() || self.autocomplete.is_some() || !self.prompt_active() {
            return false;
        }
        if self.editor.shell {
            self.editor.shell = false;
            return true;
        }
        // OpenCode's prompt Escape shortcut undoes the just-submitted prompt while the model is
        // still preparing its first answer. Once text or a tool call exists, fall through to the
        // regular two-press interrupt behavior below.
        if self.editor.is_empty()
            && let Some(sid) = self.session_id().map(str::to_string)
            && self.store.pending.get(&sid).is_none_or(Vec::is_empty)
        {
            let messages = self.store.messages(&sid);
            if let Some(index) = messages.iter().rposition(|m| m.kind == "user") {
                let user = messages[index].clone();
                let answer_started = messages[index + 1..].iter().any(|m| {
                    m.kind == "assistant"
                        && m.content.iter().any(|part| match part {
                            crate::api::types::Content::Text { text, .. } => !text.is_empty(),
                            crate::api::types::Content::Tool(_) => true,
                            crate::api::types::Content::Reasoning { .. } => false,
                        })
                });
                if !answer_started {
                    let message_id = user.id.clone();
                    self.restore_prompt(&user, true, move |app, restored| {
                        let restored = match restored {
                            Ok(prompt) => prompt,
                            Err(error) => {
                                app.toast(
                                    Toast::new("error", crate::api::error_message(&error))
                                        .duration(5000),
                                );
                                return;
                            }
                        };
                        let client = app.client.clone();
                        let session_id = sid.clone();
                        app.spawn(
                            async move {
                                client.interrupt(&session_id, false).await?;
                                client.wait(&session_id).await?;
                                client.revert_stage(&session_id, &message_id).await?;
                                client.revert_commit(&session_id).await
                            },
                            move |app, result| match result {
                                Ok(()) => {
                                    app.append_to_session_prompt(&sid, &restored);
                                    app.interrupt = 0;
                                    app.interrupt_at = None;
                                }
                                Err(error) => app.toast(
                                    Toast::new("error", crate::api::error_message(&error))
                                        .duration(5000),
                                ),
                            },
                        );
                    });
                    return true;
                }
            }
        }
        self.interrupt += 1;
        self.interrupt_at = Some(Instant::now());
        if self.interrupt >= 2 {
            self.interrupt = 0;
            if let Some(sid) = self.session_id().map(|s| s.to_string()) {
                let c = self.client.clone();
                self.call(async move { c.interrupt(&sid, true).await }, |_, _| {});
            }
        }
        true
    }
}

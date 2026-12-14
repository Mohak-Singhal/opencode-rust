//! Prompt actions: editor round-trips, option selection, submit rules, history, shell mode, autocomplete, and paste.

use super::{
    Composer, Host, MARK_TYPE, MenuMode, OptionKind, Parsed, PromptOption, empty_prompt,
    parse_slash_command, selected_command,
};
use crate::mini::prompt_shared::{
    is_compact_command, is_exit_command, is_new_command, measure_edit_text, move_prompt_history,
    normalize_prompt_content, prompt_copy, push_prompt_history, realign_editor_prompt_parts,
    resolve_editor_slash_value,
};
use crate::mini::types::{Delivery, FooterPhase, MentionRange, PromptPart, RunPrompt};
use crate::mini::util::parse_slash_head;
use crate::util::locale;

impl Composer {
    /// `openEditor({ value })`.
    pub fn open_editor(&mut self, host: &mut dyn Host, value: Option<String>) {
        host.input_clear();
        self.sync_draft();
        self.hide();
        let current = prompt_copy(&self.draft);
        let value = value.unwrap_or_else(|| current.text.clone());
        self.editing = Some(current);
        host.editor_open(value);
    }

    /// The editor closed with `content` (`None`: cancelled, `Err`: failed).
    pub fn editor_result(&mut self, host: &mut dyn Host, content: Result<Option<String>, ()>) {
        let Some(current) = self.editing.take() else {
            return;
        };
        match content {
            Ok(None) => {}
            Ok(Some(content)) => {
                let normalized = normalize_prompt_content(&content);
                let parts = realign_editor_prompt_parts(&normalized, &current.parts);
                self.restore(
                    &RunPrompt {
                        text: normalized,
                        parts,
                        shell: current.shell,
                        command: current.command.clone(),
                        ..Default::default()
                    },
                    None,
                );
            }
            Err(()) => {
                self.restore(&current, None);
                host.status("failed to open editor".into());
            }
        }
    }

    /// `select(item, delivery)`.
    pub fn select(
        &mut self,
        host: &mut dyn Host,
        term_width: usize,
        item: Option<PromptOption>,
        delivery: Delivery,
    ) {
        let options = self.options(host, term_width);
        let Some(next) = item.or_else(|| options.get(self.menu.selected as usize).cloned()) else {
            return;
        };
        match &next.kind {
            OptionKind::Slash { name, action } => {
                if *action == Some("editor") {
                    let value = resolve_editor_slash_value(self.area.plain_text());
                    self.open_editor(host, Some(value));
                    return;
                }
                if *action == Some("settings") && !self.shell {
                    self.cancel_autocomplete();
                    host.settings();
                    return;
                }
                let cursor = self.area.cursor_offset();
                let plain = self.area.plain_text().to_string();
                let head = parse_slash_head(&plain);
                let local = !self.shell && (name == "new" || is_exit_command(&format!("/{name}")));
                let separator = if !self.shell
                    && !local
                    && head.as_ref().is_some_and(|h| {
                        plain[h.end..]
                            .chars()
                            .next()
                            .is_some_and(char::is_whitespace)
                    }) {
                    ""
                } else {
                    " "
                };
                let text = format!("/{name}{separator}");
                let end = match &head {
                    Some(h) if !self.shell => {
                        measure_edit_text(if local { &plain } else { &plain[..h.end] })
                    }
                    _ => cursor,
                };
                self.area.delete_range(0, end);
                self.area.set_cursor_offset(0);
                self.area.insert_text(&text);
                self.area.set_cursor_offset(measure_edit_text(&text));
                self.hide();
                self.sync_draft();
                if !self.shell {
                    let draft = prompt_copy(&self.draft);
                    self.submit_prompt(host, term_width, draft, delivery);
                    return;
                }
                self.sync_rows();
            }
            OptionKind::Mention { value, part, .. } => {
                let cursor = self.area.cursor_offset();
                let following = self.area.get_text_range(cursor, cursor + 1);
                let append = format!("@{value}{}", if following == " " { "" } else { " " });
                let start_offset = self.at;
                self.area.delete_range(start_offset, cursor);
                self.area.set_cursor_offset(start_offset);
                self.area.insert_text(&append);
                let text = format!("@{value}");
                let end_offset = start_offset + measure_edit_text(&text);
                let mut part = part.clone();
                match &mut part {
                    PromptPart::Agent { source, .. } => {
                        *source = Some(MentionRange {
                            start: start_offset,
                            end: end_offset,
                            value: text.clone(),
                        })
                    }
                    PromptPart::File {
                        source: Some(s), ..
                    } => {
                        s.1 = MentionRange {
                            start: start_offset,
                            end: end_offset,
                            value: text.clone(),
                        }
                    }
                    _ => {}
                }
                if let PromptPart::File { url, .. } = &part
                    && let Some(prev) = self
                        .parts
                        .iter()
                        .position(|p| matches!(p, PromptPart::File { url: u, .. } if u == url))
                {
                    if let Some(pos) = self.marks.iter().position(|(_, idx)| *idx == prev) {
                        let (mark, _) = self.marks.remove(pos);
                        self.area.delete_mark(mark);
                    }
                    self.parts.remove(prev);
                    for m in self.marks.iter_mut() {
                        if m.1 > prev {
                            m.1 -= 1;
                        }
                    }
                }
                let id = self
                    .area
                    .create_mark(start_offset, end_offset, true, MARK_TYPE);
                self.marks.push((id, self.parts.len()));
                self.parts.push(part);
                self.hide();
                self.sync_draft();
                self.sync_rows();
            }
        }
    }

    /// `expand()`: descend into a directory mention.
    pub fn expand(&mut self, host: &mut dyn Host, term_width: usize) {
        let options = self.options(host, term_width);
        let Some(PromptOption {
            kind:
                OptionKind::Mention {
                    value,
                    directory: true,
                    ..
                },
            ..
        }) = options.get(self.menu.selected as usize).cloned()
        else {
            return;
        };
        let cursor = self.area.cursor_offset();
        self.area.delete_range(self.at, cursor);
        self.area.set_cursor_offset(self.at);
        self.area.insert_text(&format!("@{value}"));
        self.sync_draft();
        self.refresh(host);
    }

    /// `submitPrompt(next, delivery)`.
    pub fn submit_prompt(
        &mut self,
        host: &mut dyn Host,
        term_width: usize,
        next: RunPrompt,
        delivery: Delivery,
    ) {
        // Submitted while the prompt is not shown (from another view).
        if self.prev_view != "prompt" {
            self.draft = prompt_copy(&next);
            self.draft_cursor = usize::MAX;
        }
        if self.visible() {
            let options = self.options(host, term_width);
            if self.mode != MenuMode::Slash || !options.is_empty() {
                self.select(host, term_width, None, delivery);
                return;
            }
            self.hide();
        }
        if self.submitting {
            return;
        }
        if next.text.trim().is_empty() && !next.parts.iter().any(|p| p.is_file()) {
            let queued = if delivery == Delivery::Steer {
                host.queued_prompts()
                    .into_iter()
                    .find(|q| q.delivery == Delivery::Queue)
            } else {
                None
            };
            if let Some(q) = queued {
                host.queued_steer(q.message_id);
                return;
            }
            let running = host.state().phase == FooterPhase::Running;
            host.status(
                if running {
                    "waiting for current response"
                } else {
                    "empty prompt ignored"
                }
                .into(),
            );
            return;
        }
        let command = if next.shell {
            None
        } else {
            selected_command(&next.text, next.command.as_ref())
        };
        let lower = next.text.trim().to_lowercase();
        if delivery == Delivery::Queue
            && (next.shell
                || is_new_command(&next.text)
                || is_compact_command(&next.text)
                || is_exit_command(&next.text)
                || lower == "/settings")
        {
            host.status("this prompt cannot be queued".into());
            return;
        }
        if command.is_none() && !next.shell && is_exit_command(&next.text) {
            host.exit();
            return;
        }
        if command.is_none() && !next.shell && lower == "/settings" {
            self.reset_draft();
            host.settings();
            return;
        }
        let parsed = if command.is_some()
            || next
                .parts
                .iter()
                .any(|p| matches!(p, PromptPart::Skill { .. }))
            || next.shell
            || is_new_command(&next.text)
        {
            Parsed::None
        } else {
            parse_slash_command(&next.text, host.commands())
        };
        if matches!(parsed, Parsed::Pending) {
            host.status("loading commands".into());
            return;
        }
        let mut submit = next.clone();
        submit.delivery = Some(delivery);
        if let Some(c) = command {
            submit.command = Some(c);
        } else if let Parsed::Command(c) = parsed {
            submit.command = Some(c);
        }
        let shell_mode = next.shell;
        self.submitting = true;
        self.reset_draft();
        let accepted = host.submit(submit);
        if accepted {
            self.history = push_prompt_history(&self.history, &next);
            if shell_mode {
                self.set_shell_mode(false);
                self.draft = empty_prompt(false);
            }
        } else {
            self.restore(&next, None);
        }
        self.submitting = false;
    }

    /// `onSubmit(delivery)` (enter).
    pub fn on_submit(&mut self, host: &mut dyn Host, term_width: usize, delivery: Delivery) {
        self.sync_draft();
        let draft = prompt_copy(&self.draft);
        self.submit_prompt(host, term_width, draft, delivery);
    }

    pub fn submit_text(&mut self, host: &mut dyn Host, term_width: usize, text: &str) {
        self.submit_prompt(host, term_width, RunPrompt::text(text), Delivery::Steer);
    }

    /// `onContentChange` after a textarea edit.
    pub fn content_changed(&mut self, host: &mut dyn Host) {
        host.input_clear();
        self.sync_draft();
        self.refresh(host);
        self.sync_rows();
    }

    /// History navigation (`historyCommand`): returns false when the key falls through.
    pub fn history_command(&mut self, dir: i32) -> bool {
        if self.history.index.is_none() && dir == -1 {
            self.stash = prompt_copy(&self.draft);
        }
        let next = move_prompt_history(
            &self.history,
            dir,
            self.area.plain_text(),
            self.area.cursor_offset(),
        );
        if let (true, Some(_), Some(cursor)) = (next.apply, next.text.clone(), next.cursor) {
            self.history = next.state.clone();
            let value = match next.state.index {
                None => self.stash.clone(),
                Some(i) => next
                    .state
                    .items
                    .get(i)
                    .cloned()
                    .unwrap_or(RunPrompt::text(next.text.clone().unwrap_or_default())),
            };
            self.restore(&value, Some(cursor));
            return true;
        }
        let end = self.area.end_offset();
        if dir == -1 {
            if self.area.cursor_offset() == 0 {
                return false;
            }
            if self.area.visual_cursor(self.width).0 == 0 {
                self.area.set_cursor_offset(0);
                return true;
            }
            self.area.move_up(self.width);
            return true;
        }
        if self.area.cursor_offset() == end {
            return false;
        }
        let rows = self.area.virtual_line_count(self.width);
        if self.area.visual_cursor(self.width).0 + 1 >= rows {
            self.area.set_cursor_offset(end);
            return true;
        }
        self.area.move_down(self.width);
        true
    }

    /// Shell mode toggle on `!` at offset 0.
    pub fn enter_shell(&mut self) -> bool {
        if self.shell || self.area.cursor_offset() != 0 {
            return false;
        }
        self.set_shell_mode(true);
        true
    }

    pub fn leave_shell(&mut self, backspace: bool) -> bool {
        if !self.shell {
            return false;
        }
        if backspace && self.area.cursor_offset() != 0 {
            return false;
        }
        self.set_shell_mode(false);
        true
    }

    pub fn menu_move(&mut self, host: &dyn Host, term_width: usize, dir: i64) {
        let count = self.options(host, term_width).len() as i64;
        let limit = self.menu_limit(host, term_width) as i64;
        self.menu.move_by(dir, count, limit);
    }

    pub fn autocomplete_hide(&mut self) {
        self.cancel_autocomplete();
    }

    /// `prompt.autocomplete.select` / `.complete`.
    pub fn autocomplete_select(&mut self, host: &mut dyn Host, term_width: usize, complete: bool) {
        let options = self.options(host, term_width);
        if self.mode == MenuMode::Slash && options.is_empty() {
            self.hide();
            return;
        }
        if complete
            && let Some(PromptOption {
                kind:
                    OptionKind::Mention {
                        directory: true, ..
                    },
                ..
            }) = options.get(self.menu.selected as usize)
        {
            self.expand(host, term_width);
            return;
        }
        self.select(host, term_width, None, Delivery::Steer);
    }

    /// Paste text (bracketed paste).
    pub fn paste(&mut self, host: &mut dyn Host, text: &str) {
        let normalized = locale::strip_ansi(text)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        self.area.insert_text(&normalized);
        self.hide();
        self.sync_draft();
        self.sync_rows();
        let _ = host;
    }

    /// Track view changes (`createEffect` on `input.view()`): leaving the prompt saves the draft,
    /// returning restores it.
    pub fn view_changed(&mut self, kind: &str) {
        if kind == self.prev_view {
            return;
        }
        if self.prev_view == "prompt" {
            self.sync_draft();
            self.draft_cursor = self.area.cursor_offset();
        }
        self.hide();
        self.prev_view = kind.to_string();
        // Back on the prompt, the draft keeps its caret.
        if kind == "prompt" {
            let draft = self.draft.clone();
            self.restore(&draft, Some(self.draft_cursor));
        }
    }

    /// `replacePrompt` (undo of a queued prompt).
    pub fn replace_prompt(&mut self, prompt: &RunPrompt) {
        self.restore(prompt, None);
    }
}

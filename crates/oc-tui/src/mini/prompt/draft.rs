//! Draft state: rows, mention parts tracked by extmarks, restore, shell mode, and query refresh.

use super::{Composer, Host, MARK_TYPE, MenuMode, empty_prompt, selected_command};
use crate::mini::cell::{Color, StyledChunk};
use crate::mini::prompt_shared::{measure_edit_text, prompt_copy};
use crate::mini::text::{WrapMode, layout};
use crate::mini::types::{MentionRange, PromptPart, RunPrompt};
use crate::mini::util::{mention_trigger_index, slash_trigger_index};

impl Composer {
    pub fn hide(&mut self) {
        self.mode = MenuMode::Off;
        self.query.clear();
        self.menu.reset();
    }

    /// `syncRows`: the composer's row count after an edit.
    pub fn sync_rows(&mut self) {
        self.lines = self.area.line_count().max(self.visual_rows());
    }

    /// Visual rows of the textarea: the wrapped text, or the wrapped placeholder while empty.
    pub(super) fn visual_rows(&self) -> usize {
        if self.area.plain_text().is_empty() && !self.placeholder.is_empty() {
            return layout(
                &[StyledChunk::plain(self.placeholder.clone(), Color::WHITE)],
                self.width.max(1),
                WrapMode::Word,
                false,
            )
            .len()
            .max(1);
        }
        self.area.virtual_line_count(self.width)
    }

    fn sync_parts(&mut self) {
        let mut next: Vec<Option<PromptPart>> = self
            .parts
            .iter()
            .map(|p| match p {
                PromptPart::File { source: None, .. } => Some(p.clone()),
                _ => None,
            })
            .collect();
        let mut tracked = 0;
        for m in self.area.marks.clone() {
            if m.type_id != MARK_TYPE {
                continue;
            }
            let Some(&(_, idx)) = self.marks.iter().find(|(id, _)| *id == m.id) else {
                continue;
            };
            let Some(part) = self.parts.get(idx) else {
                continue;
            };
            let text = self.area.get_text_range(m.start, m.end);
            let prev = match part {
                PromptPart::Agent { name, source } => source
                    .as_ref()
                    .map(|s| s.value.clone())
                    .unwrap_or(format!("@{name}")),
                PromptPart::Skill { id, source } => source
                    .as_ref()
                    .map(|s| s.value.clone())
                    .unwrap_or(format!("/{id}")),
                PromptPart::File {
                    filename, source, ..
                } => source
                    .as_ref()
                    .map(|s| s.1.value.clone())
                    .unwrap_or(format!("@{}", filename.clone().unwrap_or_default())),
            };
            if text != prev {
                continue;
            }
            let mut copy = part.clone();
            match &mut copy {
                PromptPart::Agent { source, .. } | PromptPart::Skill { source, .. } => {
                    *source = Some(MentionRange {
                        start: m.start,
                        end: m.end,
                        value: text,
                    })
                }
                PromptPart::File {
                    source: Some(s), ..
                } => {
                    s.1 = MentionRange {
                        start: m.start,
                        end: m.end,
                        value: text,
                    }
                }
                _ => {}
            }
            tracked += 1;
            next[idx] = Some(copy);
        }
        let retained: Vec<PromptPart> = next.into_iter().flatten().collect();
        let stale = tracked != self.marks.len() || retained.len() != self.parts.len();
        self.parts = retained.clone();
        if stale {
            self.restore_parts(&retained);
        }
    }

    fn clear_parts(&mut self) {
        self.area.clear_marks();
        self.parts.clear();
        self.marks.clear();
    }

    fn restore_parts(&mut self, value: &[PromptPart]) {
        self.clear_parts();
        self.parts = value.to_vec();
        for (idx, item) in self.parts.clone().iter().enumerate() {
            let range = match item {
                PromptPart::File { source, .. } => source.as_ref().map(|s| (s.1.start, s.1.end)),
                PromptPart::Agent { source, .. } | PromptPart::Skill { source, .. } => {
                    source.as_ref().map(|s| (s.start, s.end))
                }
            };
            let Some((start, end)) = range else { continue };
            let id = self.area.create_mark(start, end, true, MARK_TYPE);
            self.marks.push((id, idx));
        }
    }

    /// `restore(value, cursor)`.
    pub fn restore(&mut self, value: &RunPrompt, cursor: Option<usize>) {
        self.draft = prompt_copy(value);
        self.draft_cursor = cursor.unwrap_or(usize::MAX);
        self.shell = value.shell;
        self.hide();
        self.area.set_text(&value.text);
        self.restore_parts(&value.parts);
        let end = measure_edit_text(&value.text);
        self.area.set_cursor_offset(cursor.unwrap_or(end).min(end));
        self.sync_rows();
    }

    pub(super) fn reset_draft(&mut self) {
        self.area.set_text("");
        self.clear_parts();
        self.hide();
        self.draft = empty_prompt(self.shell);
        self.draft_cursor = 0;
        self.sync_rows();
    }

    pub(super) fn set_shell_mode(&mut self, value: bool) {
        self.shell = value;
        if value {
            self.draft.shell = true;
        } else {
            self.draft = RunPrompt {
                text: self.draft.text.clone(),
                parts: self.draft.parts.clone(),
                ..Default::default()
            };
        }
    }

    /// `refresh()`: open, update or close the autocomplete after an edit.
    pub fn refresh(&mut self, host: &mut dyn Host) {
        let cursor = self.area.cursor_offset();
        let before = self.area.get_text_range(0, cursor);
        let slash =
            slash_trigger_index(&before).map(|at| (at, self.area.get_text_range(at + 1, cursor)));
        if self.mode == MenuMode::Slash {
            match slash {
                None => self.hide(),
                Some((at, value)) => {
                    self.at = at;
                    self.set_query(host, value);
                }
            }
            return;
        }
        if let Some((at, value)) = slash {
            self.at = at;
            self.menu.reset();
            self.mode = MenuMode::Slash;
            self.set_query(host, value);
            return;
        }
        if self.visible() && self.mode == MenuMode::Mention {
            let query = self.area.get_text_range(self.at, cursor);
            if cursor <= self.at || query.chars().any(char::is_whitespace) {
                self.hide();
                return;
            }
            let q = self.area.get_text_range(self.at + 1, cursor);
            self.set_query(host, q);
            return;
        }
        if cursor == 0 {
            return;
        }
        if let Some(idx) = mention_trigger_index(&before) {
            self.at = idx;
            self.menu.reset();
            self.mode = MenuMode::Mention;
            let q = self.area.get_text_range(idx + 1, cursor);
            self.set_query(host, q);
        }
    }

    fn set_query(&mut self, host: &mut dyn Host, value: String) {
        if value != self.query || self.files_query.is_none() {
            self.menu.reset();
        }
        self.query = value;
        if self.mode == MenuMode::Mention
            && self.files_query.as_deref() != Some(self.query.as_str())
        {
            self.files_query = Some(self.query.clone());
            // The results answer this query (`createResource(query, …)`); the search itself uses its base.
            host.find_files(self.query.clone());
        }
    }

    /// File search results for `query` (the resource behind `files()`).
    pub fn set_files(&mut self, query: &str, files: Vec<String>) {
        if self.files_query.as_deref() == Some(query) {
            self.files = files;
        }
    }

    /// `syncDraft()`.
    pub fn sync_draft(&mut self) {
        self.sync_parts();
        let text = self.area.plain_text().to_string();
        let command = if self.shell {
            None
        } else {
            selected_command(&text, self.draft.command.as_ref())
        };
        self.draft = RunPrompt {
            text,
            parts: self.parts.clone(),
            shell: self.shell,
            command,
            ..Default::default()
        };
    }

    pub fn current(&mut self) -> RunPrompt {
        self.sync_draft();
        prompt_copy(&self.draft)
    }

    /// `requestExit()` (ctrl+c): clear a draft first, else request exit.
    pub fn request_exit(&mut self, host: &mut dyn Host, prompt_active: bool) -> bool {
        let text = self.area.plain_text().to_string();
        if prompt_active && (!text.is_empty() || self.draft.parts.iter().any(|p| p.is_file())) {
            host.input_clear();
            self.reset_draft();
            return true;
        }
        host.exit_request()
    }

    pub(super) fn cancel_autocomplete(&mut self) {
        let cursor = self.area.cursor_offset();
        let start = self.at;
        self.area.delete_range(start, cursor);
        self.area.set_cursor_offset(start);
        self.hide();
        self.sync_draft();
        self.sync_rows();
    }
}

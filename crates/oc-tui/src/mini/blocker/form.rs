//! The form blocker body (`footer.form.tsx`): field navigation, keys, choices, and submission.

use crate::keymap::Stroke;
use crate::mini::form_shared::{
    FormBodyState, FormReply, create_form_body_state, form_acknowledge, form_commit_input,
    form_confirm, form_current, form_input, form_move, form_pick, form_reply, form_set_draft,
    form_set_error, form_set_external_ready, form_set_field, form_set_selected,
    form_set_submitting, form_single, form_unsupported, form_validate, form_visible_count,
};
use crate::mini::textarea::TextArea;
use crate::mini::types::MiniForm;
use crate::ui::form as uf;
use serde_json::Value;

mod blocks;
mod render;

pub enum FormOutcome {
    None,
    Reply(FormReply),
    Cancel,
}

pub struct FormBody {
    state: FormBodyState,
    area: TextArea,
    scroll: usize,
}

impl FormBody {
    pub fn new(f: &MiniForm) -> FormBody {
        FormBody {
            state: create_form_body_state(&f.form),
            area: TextArea::new(),
            scroll: 0,
        }
    }

    pub fn form_id(&self) -> &str {
        &self.state.form_id
    }

    fn editing(&self, f: &MiniForm) -> bool {
        form_unsupported(&f.form).is_none()
            && !form_confirm(&f.form, &self.state)
            && (form_current(&f.form, &self.state).is_some_and(uf::textual) || self.state.editing)
    }

    fn sync_area(&mut self, f: &MiniForm) {
        let value = form_input(&self.state, form_current(&f.form, &self.state));
        if self.area.plain_text() != value {
            self.area.set_text(&value);
        }
    }

    fn submit(&mut self, f: &MiniForm, next: FormBodyState) -> FormOutcome {
        if let Some(invalid) = form_validate(&f.form, &next) {
            self.state = form_set_error(&next, &invalid);
            return FormOutcome::None;
        }
        match form_reply(f, &next) {
            Some(r) => {
                self.state = form_set_submitting(&next, true, "");
                FormOutcome::Reply(r)
            }
            None => {
                self.state = next;
                FormOutcome::None
            }
        }
    }

    pub fn failed(&mut self, error: String) {
        self.state = form_set_error(&self.state, &error);
    }

    fn move_field(&mut self, f: &MiniForm, direction: i64) {
        let n = form_visible_count(&f.form, &self.state) as i64 + 1;
        let next = ((self.state.field as i64 + direction + n) % n) as usize;
        if direction < 0 || form_confirm(&f.form, &self.state) {
            self.state = form_set_field(&self.state, &f.form, next);
            return;
        }
        if let Some(field) = form_current(&f.form, &self.state) {
            let key = uf::key(field);
            if uf::kind(field) == "external" {
                if self.state.answers.get(&key) != Some(&Value::Bool(true)) {
                    self.state =
                        form_set_error(&self.state, &format!("Acknowledge {}", uf::label(field)));
                    return;
                }
            } else if let Some(invalid) = uf::validate(field, self.state.answers.get(&key)) {
                self.state = form_set_error(&self.state, &invalid);
                return;
            }
        }
        self.state = form_set_field(&self.state, &f.form, next);
    }

    pub fn key(&mut self, s: &Stroke, f: &MiniForm, _width: usize) -> FormOutcome {
        if self.state.submitting {
            return FormOutcome::None;
        }
        let name = s.name.as_str();
        if name == "escape" {
            self.state = form_set_submitting(&self.state, true, "");
            return FormOutcome::Cancel;
        }
        if name == "pageup" || name == "pagedown" {
            self.scroll = if name == "pageup" {
                self.scroll.saturating_sub(4)
            } else {
                self.scroll + 4
            };
            return FormOutcome::None;
        }
        if form_unsupported(&f.form).is_some() {
            return FormOutcome::None;
        }
        if self.editing(f) {
            self.sync_area(f);
            if name == "return" && !s.shift && !s.meta {
                let next = form_commit_input(&self.state, &f.form, self.area.plain_text());
                self.state = next.clone();
                if !next.error.is_empty() {
                    return FormOutcome::None;
                }
                if form_single(&f.form) {
                    return self.submit(f, next);
                }
                self.state = form_set_field(&next, &f.form, next.field + 1);
                return FormOutcome::None;
            }
            if let Some(c) = s.is_char() {
                self.area.insert_text(&c.to_string());
            } else {
                match name {
                    "backspace" => self.area.delete_char_backward(),
                    "delete" => self.area.delete_char(),
                    "left" => self.area.move_left(),
                    "right" => self.area.move_right(),
                    _ if s.ctrl && name == "a" => self.area.line_home(),
                    _ if s.ctrl && name == "e" => self.area.line_end(),
                    _ if s.ctrl && name == "w" => self.area.delete_word_backward(),
                    _ if s.ctrl && name == "u" => self.area.delete_to_line_start(),
                    _ if s.ctrl && name == "j" => self.area.newline(),
                    _ => {}
                }
            }
            self.state = form_set_draft(
                &self.state,
                form_current(&f.form, &self.state),
                self.area.plain_text(),
            );
            return FormOutcome::None;
        }
        if matches!(name, "tab" | "left" | "right" | "h" | "l") {
            let dir = if s.shift || name == "left" || name == "h" {
                -1
            } else {
                1
            };
            self.move_field(f, dir);
            return FormOutcome::None;
        }
        if form_confirm(&f.form, &self.state) && name == "return" {
            let st = self.state.clone();
            return self.submit(f, st);
        }
        let current = form_current(&f.form, &self.state).cloned();
        if let Some(field) = &current
            && uf::kind(field) == "external"
            && name == "return"
        {
            let key = uf::key(field);
            if self.state.answers.get(&key) == Some(&Value::Bool(true)) {
                if form_single(&f.form) {
                    let st = self.state.clone();
                    return self.submit(f, st);
                }
                self.move_field(f, 1);
                return FormOutcome::None;
            }
            if self.state.external_ready.contains(&key) {
                let next = form_acknowledge(&self.state, &f.form);
                self.state = next.clone();
                if form_single(&f.form) {
                    return self.submit(f, next);
                }
                return FormOutcome::None;
            }
            let url = field
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or_default()
                .to_string();
            crate::app::commands::open_url(&url);
            self.state = form_set_external_ready(&self.state, &key);
            return FormOutcome::None;
        }
        let rows = current.as_ref().map(uf::rows).unwrap_or_default();
        let total = rows.len() + usize::from(current.as_ref().is_some_and(uf::custom));
        if let Some(d) = s.is_char().and_then(|c| c.to_digit(10))
            && d >= 1
            && (d as usize) <= total.min(9)
        {
            return self.choose(f, d as usize - 1);
        }
        match name {
            "up" | "k" => self.state = form_move(&self.state, &f.form, -1),
            "down" | "j" => self.state = form_move(&self.state, &f.form, 1),
            "return" => {
                let sel = self.state.selected;
                return self.choose(f, sel);
            }
            _ => {}
        }
        FormOutcome::None
    }

    fn choose(&mut self, f: &MiniForm, selected: usize) -> FormOutcome {
        let base = form_set_selected(&self.state, selected);
        let next = form_pick(&base, &f.form);
        self.state = next.clone();
        let multiple =
            form_current(&f.form, &self.state).is_some_and(|fld| uf::kind(fld) == "multiselect");
        if next.editing {
            self.sync_area(f);
            return FormOutcome::None;
        }
        if multiple {
            return FormOutcome::None;
        }
        if form_single(&f.form) {
            return self.submit(f, next);
        }
        FormOutcome::None
    }

    pub fn paste(&mut self, text: &str) {
        self.area.insert_text(text);
    }
}

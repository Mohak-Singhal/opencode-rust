//! Form interaction (spec §2.9): field editing, submit, and cancel.

use crate::api::types::{FormInfo, LocationRef};
use crate::app::{App, FormUi};
use crate::keymap::{Match, Stroke};
use crate::ui::dialog::Body;
use crate::ui::form as F;
use serde_json::{Value, json};

impl App {
    pub fn form_state(&mut self) -> Option<(FormInfo, Option<LocationRef>, Vec<Value>)> {
        let (form, loc) = self.active_form()?;
        let ui = self.form_ui.get_or_insert_with(|| FormUi {
            id: form.id.clone(),
            answers: F::initial(&form.fields),
            ..Default::default()
        });
        if ui.id != form.id {
            *ui = FormUi {
                id: form.id.clone(),
                answers: F::initial(&form.fields),
                ..Default::default()
            };
        }
        let fields = F::visible(&form.fields, &ui.answers);
        Some((form, loc, fields))
    }

    pub(super) fn form_key(&mut self, s: &Stroke) -> bool {
        let Some((form, loc, fields)) = self.form_state() else {
            return false;
        };
        let single = fields.len() == 1
            && (F::kind(&fields[0]) == "boolean"
                || (F::kind(&fields[0]) == "string" && F::options(&fields[0]).is_some()));
        let tabs = if single { 1 } else { fields.len() + 1 };
        let ui = self
            .form_ui
            .as_mut()
            .expect("form_ui is set while a form is open");
        let tab = ui.tab.min(tabs - 1);
        let field = fields.get(tab).cloned();
        let review = field.is_none();
        let kb = self.keybinds.clone();
        let exit = kb.match_command("app.exit", std::slice::from_ref(s)) == Match::Full;
        // Editing a textual field or custom answer.
        let textual = field.as_ref().is_some_and(F::textual);
        if textual || ui.editing {
            let f = field.clone().expect("textual implies field is Some");
            match s.name.as_str() {
                "tab" => {
                    let commit = commit_text(&f, &ui.text);
                    match commit {
                        Err(e) if !s.shift => ui.error = Some(e),
                        r => {
                            if let Ok(v) = r {
                                set_answer(ui, &f, v);
                            }
                            ui.error = None;
                            ui.editing = false;
                            ui.tab = if s.shift {
                                (tab + tabs - 1) % tabs
                            } else {
                                (tab + 1) % tabs
                            };
                            load_text(ui, fields.get(ui.tab));
                        }
                    }
                    return true;
                }
                "return" if !s.shift && !s.meta => {
                    match commit_text(&f, &ui.text) {
                        Ok(v) => {
                            set_answer(ui, &f, v);
                            ui.error = None;
                            ui.editing = false;
                            if single {
                                self.form_submit(&form, loc.as_ref());
                            } else if F::kind(&f) != "multiselect" {
                                ui.tab = (tab + 1) % tabs;
                                load_text(ui, fields.get(ui.tab));
                            }
                        }
                        Err(e) => ui.error = Some(e),
                    }
                    return true;
                }
                "escape" => {
                    if ui.editing {
                        ui.editing = false;
                    } else {
                        self.form_cancel(&form, loc.as_ref());
                    }
                    return true;
                }
                "c" if s.ctrl => {
                    if !ui.text.is_empty() {
                        ui.text.clear();
                    } else if ui.editing {
                        ui.editing = false;
                    } else {
                        self.form_cancel(&form, loc.as_ref());
                    }
                    return true;
                }
                "backspace" => {
                    ui.text.pop();
                    return true;
                }
                "up" if ui.editing => {
                    ui.editing = false;
                    ui.row = ui.row.saturating_sub(1);
                    return true;
                }
                _ => {
                    if let Some(c) = s.is_char() {
                        ui.text.push(c);
                        return true;
                    }
                    return exit;
                }
            }
        }
        if review {
            match s.name.as_str() {
                "return" => self.form_submit(&form, loc.as_ref()),
                "up" | "k" => ui.review_scroll = ui.review_scroll.saturating_sub(1),
                "down" | "j" => ui.review_scroll += 1,
                "left" | "h" => ui.tab = (tab + tabs - 1) % tabs,
                "right" | "l" | "tab" => {
                    ui.tab = if s.shift {
                        (tab + tabs - 1) % tabs
                    } else {
                        (tab + 1) % tabs
                    }
                }
                "escape" => self.form_cancel(&form, loc.as_ref()),
                _ if exit => self.form_cancel(&form, loc.as_ref()),
                _ => return false,
            }
            return true;
        }
        let f = field.expect("field is Some past the textual and editing branch");
        if F::kind(&f) == "external" {
            match s.name.as_str() {
                "return" => {
                    let url = f
                        .get("url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string();
                    let k = F::key(&f);
                    if ui.acknowledged.contains(&k) {
                        ui.tab = (tab + 1) % tabs;
                    } else {
                        super::super::commands::open_url(&url);
                        ui.acknowledged.insert(k);
                    }
                }
                "c" => {
                    let url = f
                        .get("url")
                        .and_then(|u| u.as_str())
                        .unwrap_or("")
                        .to_string();
                    self.copy(&url, "Copied URL to clipboard");
                }
                "escape" => self.form_cancel(&form, loc.as_ref()),
                "tab" | "right" | "l" => {
                    ui.tab = if s.shift {
                        (tab + tabs - 1) % tabs
                    } else {
                        (tab + 1) % tabs
                    }
                }
                "left" | "h" => ui.tab = (tab + tabs - 1) % tabs,
                _ => return exit,
            }
            return true;
        }
        let rows = F::rows(&f);
        let custom = F::custom(&f);
        let count = rows.len() + usize::from(custom);
        let multi = F::kind(&f) == "multiselect";
        let activate = |ui: &mut FormUi, row: usize| -> bool {
            if row < rows.len() {
                let v = rows[row].0.clone();
                if multi {
                    let mut cur: Vec<Value> = ui
                        .answers
                        .get(&F::key(&f))
                        .and_then(|a| a.as_array().cloned())
                        .unwrap_or_default();
                    match cur.iter().position(|x| *x == v) {
                        Some(i) => {
                            cur.remove(i);
                        }
                        None => cur.push(v),
                    }
                    ui.answers.insert(F::key(&f), Value::Array(cur));
                    false
                } else {
                    ui.answers.insert(F::key(&f), v);
                    true
                }
            } else {
                ui.editing = true;
                ui.text.clear();
                false
            }
        };
        match s.name.as_str() {
            "left" | "h" if !s.ctrl => ui.tab = (tab + tabs - 1) % tabs,
            "right" | "l" if !s.ctrl => ui.tab = (tab + 1) % tabs,
            "tab" => {
                ui.tab = if s.shift {
                    (tab + tabs - 1) % tabs
                } else {
                    (tab + 1) % tabs
                }
            }
            "up" | "k" => ui.row = (ui.row + count.max(1) - 1) % count.max(1),
            "down" | "j" => ui.row = (ui.row + 1) % count.max(1),
            "space" if multi => {
                activate(ui, ui.row);
            }
            "return" => {
                let row = ui.row;
                if activate(ui, row) {
                    if single {
                        self.form_submit(&form, loc.as_ref());
                    } else {
                        ui.tab = (tab + 1) % tabs;
                        ui.row = 0;
                    }
                }
            }
            "escape" => self.form_cancel(&form, loc.as_ref()),
            n if n.len() == 1
                && n.chars()
                    .next()
                    .expect("guard checked n.len() == 1")
                    .is_ascii_digit()
                && n != "0" =>
            {
                let i = n
                    .parse::<usize>()
                    .expect("guard checked n is one ASCII digit and not 0")
                    - 1;
                if i < count.min(9) {
                    ui.row = i;
                    if activate(ui, i) {
                        if single {
                            self.form_submit(&form, loc.as_ref());
                        } else {
                            ui.tab = (tab + 1) % tabs;
                            ui.row = 0;
                        }
                    }
                }
            }
            _ => {
                if exit {
                    self.form_cancel(&form, loc.as_ref());
                    return true;
                }
                if custom
                    && ui.row == rows.len()
                    && let Some(c) = s.is_char()
                {
                    ui.editing = true;
                    ui.text.push(c);
                    return true;
                }
                return false;
            }
        }
        true
    }

    fn form_submit(&mut self, form: &FormInfo, loc: Option<&LocationRef>) {
        let Some(ui) = self.form_ui.clone() else {
            return;
        };
        let fields = F::visible(&form.fields, &ui.answers);
        for f in &fields {
            if F::kind(f) == "external" {
                if !ui.acknowledged.contains(&F::key(f)) {
                    if let Some(u) = self.form_ui.as_mut() {
                        u.error = Some(format!(
                            "External action must be acknowledged: {}",
                            F::label(f)
                        ));
                    }
                    return;
                }
                continue;
            }
            if let Some(e) = F::validate(f, ui.answers.get(&F::key(f))) {
                if let Some(u) = self.form_ui.as_mut() {
                    u.error = Some(e);
                }
                return;
            }
        }
        let mut answer = serde_json::Map::new();
        for f in &fields {
            if let Some(v) = ui.answers.get(&F::key(f)) {
                answer.insert(F::key(f), v.clone());
            }
        }
        let c = self.client.clone();
        let sid = form.session_id.clone();
        let fid = form.id.clone();
        let dir = loc.map(|l| l.directory.clone());
        self.store.remove_form(&sid, &fid);
        self.form_ui = None;
        self.call(
            async move {
                c.form_reply(&sid, &fid, Value::Object(answer), dir.as_deref())
                    .await
            },
            |_, _| {},
        );
    }

    /// `DialogButtons` `onActive`: the top dialog's button `i` becomes the active one.
    pub(super) fn dialog_button_hover(&mut self, i: usize) {
        match self.dialogs.last_mut().map(|d| &mut d.body) {
            Some(Body::Confirm { confirm, .. }) => *confirm = i == 1,
            Some(Body::Text(td)) => {
                if let Some(b) = td.buttons.as_mut().filter(|b| i < b.labels.len()) {
                    b.active = i;
                }
            }
            _ => return,
        }
        self.dirty = true;
    }

    fn form_cancel(&mut self, form: &FormInfo, loc: Option<&LocationRef>) {
        let c = self.client.clone();
        let sid = form.session_id.clone();
        let fid = form.id.clone();
        let dir = loc.map(|l| l.directory.clone());
        self.store.remove_form(&sid, &fid);
        self.form_ui = None;
        self.call(
            async move { c.form_cancel(&sid, &fid, dir.as_deref()).await },
            |_, _| {},
        );
    }
}

fn commit_text(f: &Value, text: &str) -> Result<Value, String> {
    let v = match F::kind(f) {
        "number" | "integer" => {
            if text.trim().is_empty() {
                return F::validate(f, None).map(Err).unwrap_or(Ok(Value::Null));
            }
            match text.trim().parse::<f64>() {
                Ok(n) => json!(n),
                Err(_) => return Err("Expected a number".into()),
            }
        }
        "multiselect" => {
            return Ok(Value::String(text.to_string()));
        }
        _ => Value::String(text.to_string()),
    };
    match F::validate(f, Some(&v)) {
        Some(e) => Err(e),
        None => Ok(v),
    }
}

fn set_answer(ui: &mut FormUi, f: &Value, v: Value) {
    if v.is_null() {
        return;
    }
    let key = F::key(f);
    if F::kind(f) == "multiselect" {
        let mut cur: Vec<Value> = ui
            .answers
            .get(&key)
            .and_then(|a| a.as_array().cloned())
            .unwrap_or_default();
        if v.as_str().is_some_and(|s| !s.is_empty()) && !cur.contains(&v) {
            cur.push(v);
        }
        ui.answers.insert(key, Value::Array(cur));
        return;
    }
    ui.answers.insert(key, v);
}

fn load_text(ui: &mut FormUi, f: Option<&Value>) {
    ui.text = match f {
        Some(f) if F::textual(f) => match ui.answers.get(&F::key(f)) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    };
}

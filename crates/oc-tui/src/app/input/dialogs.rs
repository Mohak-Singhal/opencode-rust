//! Dialog interaction: keys, selection, text submission, and actions per dialog purpose.

use crate::app::{App, Toast};
use crate::ui::dialog::{self, Body, Outcome};
use serde_json::Value;

impl App {
    pub fn close_dialog(&mut self) {
        if let Some(d) = self.dialogs.pop() {
            if let Body::Media(viewer) = &d.body
                && viewer.pip
            {
                self.pip_media = Some((**viewer).clone());
            }
            if d.purpose == "theme"
                && let Some(initial) = self.theme_preview_initial.take()
            {
                self.set_theme(&initial, false);
            }
            if d.purpose == "go-connect" {
                self.go_connect_closed(&d);
            }
        }
        self.dirty = true;
    }

    pub fn dialog_outcome(&mut self, o: Outcome) {
        let Some(d) = self.dialogs.last().cloned() else {
            return;
        };
        let purpose = d.purpose.clone();
        if purpose == "integration" && self.integration_outcome(&o) {
            return;
        }
        match o {
            Outcome::None | Outcome::Handled => {}
            Outcome::Back if purpose == "open-worktrees" => {
                self.dialogs.clear();
                self.open_open_dialog();
            }
            Outcome::Close | Outcome::Back => self.close_dialog(),
            Outcome::Filter(f) => {
                if purpose == "session" {
                    self.session_filter_changed(&f);
                }
                if purpose == "open" {
                    self.open_filter_changed(&f);
                }
                if purpose == "model" {
                    self.model_filter_changed(&f);
                }
                if purpose == "palette"
                    && let Some(sel) = self.dialogs.last_mut().and_then(|d| d.sel())
                {
                    for o in sel.options.iter_mut() {
                        if o.value.starts_with("setting:") {
                            o.disabled = f.is_empty();
                        }
                        if o.value.starts_with("suggested:") {
                            o.disabled = !f.is_empty();
                        }
                    }
                }
                if purpose == "model"
                    && let Some(sel) = self.dialogs.last_mut().and_then(|d| d.sel())
                {
                    // Favorites and Recent sections only show without a search; the full list then holds them.
                    let sectioned: Vec<String> = sel
                        .options
                        .iter()
                        .filter_map(|o| o.value.strip_prefix("section:").map(|v| v.to_string()))
                        .collect();
                    for o in sel.options.iter_mut() {
                        if o.value.starts_with("section:") {
                            o.disabled = !f.is_empty();
                        } else if sectioned.contains(&o.value) {
                            o.disabled = f.is_empty();
                        }
                    }
                    sel.focus_current_option();
                }
                if purpose == "theme" {
                    let first = self
                        .dialogs
                        .last_mut()
                        .and_then(|d| d.sel())
                        .and_then(|s| s.selected_value());
                    match (f.is_empty(), first) {
                        (true, _) => {
                            if let Some(i) = self.theme_preview_initial.clone() {
                                self.set_theme(&i, false);
                            }
                        }
                        (false, Some(v)) => {
                            self.set_theme(&v, false);
                        }
                        _ => {}
                    }
                }
            }
            Outcome::Moved(v) => {
                if purpose == "timeline" {
                    self.jump_to_message(&v);
                }
                if purpose == "theme" {
                    self.set_theme(&v, false);
                }
                if let Some(sel) = self.dialogs.last_mut().and_then(|d| d.sel()) {
                    // Any cursor move cancels a pending delete confirmation.
                    for o in sel.options.iter_mut() {
                        o.bg = None;
                        o.fg = None;
                    }
                }
                if purpose == "session" || purpose == "stash" {
                    self.reset_confirm();
                }
                if purpose == "session" {
                    self.refresh_session_list();
                }
                if purpose == "plugins" {
                    self.plugins_moved(&v);
                }
                if purpose == "worktrees"
                    && let Some(d) = self.dialogs.last_mut()
                    && let Some(armed) = d
                        .data
                        .get("armed")
                        .and_then(|a| a.as_str())
                        .map(|s| s.to_string())
                {
                    if let Some(o) = d.data.as_object_mut() {
                        o.remove("armed");
                    }
                    if let Some(sel) = d.sel()
                        && let Some(o) = sel.options.iter_mut().find(|o| o.value == armed)
                    {
                        o.title = crate::util::locale::abbreviate_home(&armed[2..]);
                    }
                }
            }
            Outcome::Select(v) => self.dialog_select(&purpose, &v, &d),
            Outcome::Submit(text) => self.dialog_submit(&purpose, &text, &d),
            Outcome::Confirm(yes) if purpose == "worktree-force" => {
                self.close_dialog();
                if yes {
                    let project = d
                        .data
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let dir = d
                        .data
                        .get("dir")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let c = self.client.clone();
                    let p = project.clone();
                    self.spawn(
                        async move { c.worktree_remove(&p, &dir, true).await },
                        move |app, r| match r {
                            Ok(_) => {
                                if app.dialogs.last().is_some_and(|d| d.purpose == "worktrees") {
                                    app.worktree_action("dialog.move_session.refresh", None);
                                }
                            }
                            Err(e) => app.toast(
                                Toast::new("error", crate::api::error_message(&e))
                                    .title("Failed to delete worktree"),
                            ),
                        },
                    );
                }
            }
            Outcome::Confirm(_) => self.close_dialog(),
            Outcome::Action(id, v) => self.dialog_action(&purpose, &id, v),
            Outcome::Key(k) => self.dialog_key(&purpose, &k, &d),
        }
        self.dirty = true;
    }

    /// Purpose-specific keys of text dialogs (`Outcome::Key`).
    fn dialog_key(&mut self, purpose: &str, key: &str, d: &dialog::Dialog) {
        match (purpose, key) {
            ("session-media" | "prompt-media", "seek-back" | "seek-forward") => {
                let delta_ms: i64 = if key == "seek-back" { -5_000 } else { 5_000 };
                let target = self.media_viewer_mut().map(|viewer| {
                    let base = viewer.seek_throttle.pending().unwrap_or(viewer.position_ms);
                    (base as i64).saturating_add(delta_ms).max(0) as u64
                });
                if let Some(target) = target {
                    self.seek_push(target);
                }
            }
            ("session-media" | "prompt-media", "copy-media-path") => {
                if let Some(Body::Media(viewer)) = self.dialogs.last().map(|dialog| &dialog.body)
                    && let Some(item) = viewer.items.get(viewer.index)
                {
                    crate::clipboard::write(&item.uri);
                    self.toast(Toast::new("info", "Media path copied"));
                }
            }
            ("export-result", "return") => self.close_dialog(),
            (super::super::update::PURPOSE, _) => self.update_dialog_key(key),
            ("execute", "c") => self.execute_copy("code"),
            (super::super::goal::PURPOSE, _) => {
                let sid = d.data.as_str().unwrap_or("").to_string();
                self.goal_key(key, &sid);
            }
            ("plugin-error", "c" | "i") => self.error_details_key(key),
            ("execute", "o") => self.execute_copy("output"),
            ("go-connect", "o" | "c") => self.go_connect_key(key),
            ("debug", "return") => {
                let text = d
                    .data
                    .get("text")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                crate::clipboard::write(&text);
                self.toast(Toast::new("info", "Debug info copied to clipboard"));
                let entries: Vec<(String, String)> = d
                    .data
                    .get("entries")
                    .and_then(|e| e.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| {
                                Some((
                                    p.get(0)?.as_str()?.to_string(),
                                    p.get(1)?.as_str()?.to_string(),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let entries: Vec<(&str, String)> = entries
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.clone()))
                    .collect();
                let body = super::super::commands::debug_dialog(self, &entries, true);
                if let Some(top) = self.dialogs.last_mut().filter(|x| x.purpose == "debug") {
                    top.body = Body::Text(Box::new(body));
                }
            }
            ("btw-answer", "c") => {
                let answer = d
                    .data
                    .get("answer")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                let question = d
                    .data
                    .get("question")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string();
                crate::clipboard::write(&answer);
                let scroll = match &d.body {
                    Body::Text(td) => td.scroll,
                    _ => 0,
                };
                let mut nd = super::super::commands::btw_answer(self, &question, &answer, true);
                if let Some(td) = nd.text_body() {
                    td.scroll = scroll;
                }
                if let Some(top) = self
                    .dialogs
                    .last_mut()
                    .filter(|x| x.purpose == "btw-answer")
                {
                    *top = nd;
                }
            }
            _ => {}
        }
    }

    fn reset_confirm(&mut self) {
        if let Some(d) = self.dialogs.last_mut() {
            d.data = Value::Null;
        }
    }
}

mod select;

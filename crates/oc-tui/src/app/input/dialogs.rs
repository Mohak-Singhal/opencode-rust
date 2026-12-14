//! Dialog interaction: keys, selection, text submission, and actions per dialog purpose.

use crate::api::types::ModelRef;
use crate::app::{App, Route, Toast};
use crate::ui::dialog::{self, Body, Outcome};
use crate::ui::prompt::ChipKind;
use serde_json::{Value, json};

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

    fn dialog_select(&mut self, purpose: &str, v: &str, d: &dialog::Dialog) {
        match purpose {
            super::super::usage::PURPOSE => self.open_usage_model(v),
            "plugins" => self.plugins_select(v),
            "palette" => {
                self.dialogs.clear();
                if let Some(path) = v.strip_prefix("setting:") {
                    let p = path.to_string();
                    self.open_settings(Some(&p));
                    return;
                }
                let id = v.strip_prefix("suggested:").unwrap_or(v).to_string();
                self.run_command(&id, None);
            }
            "agent" => {
                self.dialogs.clear();
                self.set_agent(v);
            }
            "variant" => {
                self.dialogs.clear();
                if let Some(mut m) = self.current_model() {
                    let base = self.standard_model_id(&m.provider_id, &m.id);
                    self.models
                        .set_variant(&format!("{}/{}", m.provider_id, base), Some(v));
                    m.variant = if v == "default" { None } else { Some(v.into()) };
                    self.set_model(m, false);
                }
            }
            "speed" => {
                self.dialogs.clear();
                self.set_model_speed(if v == "standard" { None } else { Some(v) });
            }
            "model" => {
                self.dialogs.clear();
                if let Some((p, m)) = v.strip_prefix("section:").unwrap_or(v).split_once('/') {
                    let mref = ModelRef {
                        provider_id: p.into(),
                        id: m.into(),
                        variant: None,
                    };
                    self.set_model(mref, true);
                    let info = self.current_model_info();
                    if let Some(info) = info
                        && !info.variants.is_empty()
                        && self
                            .current_variant()
                            .is_none_or(|cv| !info.variants.iter().any(|x| x.id == cv))
                    {
                        self.run_command("variant.list", None);
                    }
                }
            }
            "theme" => {
                self.theme_preview_initial = None;
                self.dialogs.clear();
                self.set_theme(v, true);
            }
            "settings" => self.change_setting(v, 1),
            "session" | "navigate" => {
                self.dialogs.clear();
                self.navigate(Route::Session(v.to_string()));
            }
            "timeline" => {
                self.jump_to_message(v);
                let mut opts = Vec::new();
                for (t, val, desc) in [
                    ("Jump to", "jump", "view message in session"),
                    ("Revert", "revert", "undo messages and file changes"),
                    ("Copy", "copy", "message text to clipboard"),
                    ("Fork", "fork", "create a new session"),
                ] {
                    opts.push(dialog::Opt::new(t, val).desc(desc));
                }
                let mut nd = dialog::Dialog::select(
                    "message",
                    dialog::Select::new("Message Actions", opts),
                    dialog::Size::Medium,
                );
                nd.data = json!(v);
                self.open_dialog(nd);
            }
            "message" => {
                let mid = d.data.as_str().unwrap_or("").to_string();
                let Some(sid) = self.session_id().map(|s| s.to_string()) else {
                    return;
                };
                let msg = self
                    .store
                    .messages(&sid)
                    .iter()
                    .find(|m| m.id == mid)
                    .cloned();
                self.dialogs.clear();
                match v {
                    "jump" => self.jump_to_message(&mid),
                    "copy" => {
                        if let Some(m) = msg {
                            self.copy(m.text_str(), "Message copied to clipboard!");
                        }
                    }
                    "fork" => self.open_fork(Some(mid)),
                    "revert" => self.revert_message(&sid, &mid),
                    _ => {}
                }
            }
            "fork" => {
                let Some(sid) = self.session_id().map(|s| s.to_string()) else {
                    return;
                };
                self.fork(
                    &sid,
                    if v == "full" {
                        None
                    } else {
                        Some(v.to_string())
                    },
                );
            }
            "pending" => {
                let mid = d.data.as_str().unwrap_or("").to_string();
                let Some(sid) = self.session_id().map(|s| s.to_string()) else {
                    return;
                };
                self.dialogs.clear();
                let c = self.client.clone();
                if v == "queue" {
                    self.call(
                        async move { c.inbox_update(&sid, &mid, "queue").await },
                        |_, _| {},
                    );
                } else {
                    self.call(async move { c.inbox_cancel(&sid, &mid).await }, |_, _| {});
                }
            }
            "skill" => {
                self.dialogs.clear();
                let skills = self
                    .loc()
                    .and_then(|l| l.skills.clone())
                    .unwrap_or_default();
                if let Some(s) = skills.iter().find(|s| s.id == v)
                    && !self.editor.chips.iter().any(|c| {
                        c.kind == ChipKind::Skill
                            && c.data.get("id").and_then(|x| x.as_str()) == Some(v)
                    })
                {
                    self.editor.insert_chip(
                        &format!("@{}", s.id),
                        ChipKind::Skill,
                        json!({ "id": s.id, "name": s.name }),
                        true,
                    );
                }
            }
            "stash" => {
                self.dialogs.clear();
                if let Ok(i) = v.parse::<usize>()
                    && let Some(e) = self.stash.remove(i)
                {
                    self.history.reset();
                    self.editor.set(&e.prompt);
                }
            }
            "queued" => {
                self.dialogs.clear();
                let Some(sid) = self.session_id().map(|s| s.to_string()) else {
                    return;
                };
                let id = v.to_string();
                let c = self.client.clone();
                self.call(
                    async move { c.inbox_update(&sid, &id, "steer").await },
                    |_, _| {},
                );
            }
            "mcp" => {
                self.mcp_sign_in(v);
            }
            "diff-source" => self.diff_source_selected(v),
            "terminal" => {
                self.dialogs.clear();
                let Some(sid) = self.session_id().map(|s| s.to_string()) else {
                    return;
                };
                self.terminal_open = true;
                if v == "new" {
                    self.new_terminal(&sid);
                } else {
                    self.select_terminal(&sid, Some(v));
                }
            }
            "diff-base" => self.diff_base_selected(v),
            "open" | "open-worktrees" => self.open_selected(v),
            "worktrees" => {
                let dir = v.get(2..).unwrap_or("").to_string();
                self.dialogs.clear();
                match self.session_id().map(|s| s.to_string()) {
                    Some(sid) => self.move_session(&sid, &dir),
                    None => self.set_home_location(&dir),
                }
            }
            _ => self.close_dialog(),
        }
    }

    fn dialog_submit(&mut self, purpose: &str, text: &str, d: &dialog::Dialog) {
        match purpose {
            "rename" => {
                let sid = d.data.as_str().unwrap_or("").to_string();
                self.dialogs.clear();
                if !text.trim().is_empty() {
                    self.rename(&sid, text.trim());
                }
            }
            "btw" => {
                self.dialogs.clear();
                let sid = d.data.as_str().unwrap_or("").to_string();
                if !text.trim().is_empty() {
                    self.run_command_args_btw(&sid, text);
                }
            }
            "new-worktree" | "worktree-name" => {
                let project = d
                    .data
                    .get("id")
                    .and_then(|i| i.as_str())
                    .unwrap_or("")
                    .to_string();
                let then_move = purpose == "worktree-name" && self.session_id().is_some();
                self.create_worktree(text, &project, then_move);
            }
            _ => self.close_dialog(),
        }
    }

    fn run_command_args_btw(&mut self, _sid: &str, text: &str) {
        self.run_command("session.aside", Some(text.to_string()));
    }

    fn dialog_action(&mut self, purpose: &str, id: &str, v: Option<String>) {
        if purpose == crate::ui::images::PREVIEW_PURPOSE {
            if let Some(Body::Image(p)) = self.dialogs.last_mut().map(|d| &mut d.body) {
                p.step(if id == "prev" { -1 } else { 1 });
            }
            return;
        }
        match (purpose, id) {
            ("go-upsell", _) => self.go_upsell_action(id),
            ("plugins", _) => self.plugins_action(id, v),
            ("open", "key:right") => {
                if let Some(v) = v {
                    self.open_project_worktrees(&v);
                }
            }
            ("open-worktrees", "key:left") => {
                self.dialogs.clear();
                self.open_open_dialog();
            }
            ("open-worktrees", "key:ctrl+n") => self.open_new_worktree_prompt(),
            ("session", "key:ctrl+a") => self.toggle_session_scope(),
            ("worktrees", _) => self.worktree_action(id, v),
            ("model", "model.dialog.favorite") => {
                if let Some((p, m)) = v
                    .as_deref()
                    .map(|v| v.strip_prefix("section:").unwrap_or(v))
                    .and_then(|v| v.split_once('/'))
                {
                    self.toggle_model_favorite(p, m);
                    let provider = self.dialogs.last().and_then(|d| {
                        d.data
                            .get("provider")
                            .and_then(|p| p.as_str())
                            .map(|p| p.to_string())
                    });
                    let priority: Vec<String> = self
                        .dialogs
                        .last()
                        .and_then(|d| serde_json::from_value(d.data["priority"].clone()).ok())
                        .unwrap_or_default();
                    let (filter, selected) = self
                        .dialogs
                        .last_mut()
                        .and_then(|d| d.sel())
                        .map(|s| (s.filter.clone(), s.selected_value()))
                        .unwrap_or_default();
                    self.model_dialog(provider, priority);
                    if let Some(sel) = self.dialogs.last_mut().and_then(|d| d.sel()) {
                        if !filter.is_empty() {
                            sel.set_filter(filter.clone());
                        }
                        if let Some(v) = selected
                            && let Some(i) = sel
                                .visible()
                                .iter()
                                .position(|i| sel.options[*i].value == v)
                        {
                            sel.selected = i;
                        }
                    }
                    if !filter.is_empty() {
                        self.dialog_outcome(Outcome::Filter(filter));
                    }
                }
            }
            ("model", "model.dialog.provider") => {
                self.run_command("provider.connect", None);
            }
            ("session", "session.pin.toggle") => {
                if let Some(v) = v {
                    self.pins.toggle(&v);
                }
            }
            ("session", "session.rename") => {
                if let Some(v) = v {
                    let title = self
                        .store
                        .session(&v)
                        .map(|s| s.display_title())
                        .unwrap_or_default();
                    let mut d = dialog::Dialog::new(
                        "rename",
                        Body::Prompt(dialog::PromptDialog::new(
                            "Rename session",
                            "Session title",
                            &title,
                        )),
                    );
                    d.data = json!(v);
                    self.open_dialog(d);
                }
            }
            ("session", "session.delete") | ("stash", "stash.delete") => {
                let Some(v) = v else { return };
                let key = self.keybinds.shortcut(id);
                let armed = self
                    .dialogs
                    .last()
                    .map(|d| d.data.as_str() == Some(v.as_str()))
                    .unwrap_or(false);
                if !armed && purpose == "session" {
                    if let Some(d) = self.dialogs.last_mut() {
                        d.data = json!(v);
                    }
                    self.refresh_session_list();
                    return;
                }
                if !armed {
                    let t = self.theme().clone();
                    if let Some(d) = self.dialogs.last_mut() {
                        d.data = json!(v);
                        if let Some(sel) = d.sel()
                            && let Some(o) = sel.options.iter_mut().find(|o| o.value == v)
                        {
                            o.title = format!("Press {key} again to confirm");
                            o.bg = Some(t.dialog().background.action.destructive.focused);
                            o.fg = Some(t.dialog().text.action.destructive.focused);
                        }
                    }
                    return;
                }
                if purpose == "stash" {
                    if let Ok(i) = v.parse::<usize>() {
                        self.stash.remove(i);
                    }
                    self.run_command("prompt.stash.list", None);
                    return;
                }
                let c = self.client.clone();
                let id2 = v.clone();
                self.spawn(
                    async move { c.session_delete(&id2).await },
                    move |app, r| match r {
                        Ok(_) => {
                            app.store.remove_session(&v);
                            app.tabs.retain(|t| *t != v);
                            app.save_tabs();
                            app.session_list_removed(&v);
                        }
                        Err(e) => {
                            if let Some(d) =
                                app.dialogs.last_mut().filter(|d| d.purpose == "session")
                            {
                                d.data = Value::Null;
                            }
                            app.refresh_session_list();
                            app.toast(
                                Toast::new(
                                    "error",
                                    format!(
                                        "Failed to delete session: {}",
                                        crate::api::error_message(&e)
                                    ),
                                )
                                .duration(5000),
                            );
                        }
                    },
                );
            }
            ("queued", "queued_prompt.delete") => {
                let (Some(sid), Some(v)) = (self.session_id().map(|s| s.to_string()), v) else {
                    return;
                };
                let c = self.client.clone();
                self.call(async move { c.inbox_cancel(&sid, &v).await }, |app, _| {
                    app.close_dialog()
                });
            }
            ("queued", "queued_prompt.undo") => {
                if let Some(v) = v {
                    self.undo_queued(&v);
                }
            }
            ("mcp", "dialog.mcp.toggle") => {
                let Some(name) = v else { return };
                if self.mcp_sign_in(&name) {
                    return;
                }
                let connected = self
                    .loc()
                    .and_then(|l| l.mcp.clone())
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.name == name && s.status.status == "connected");
                let c = self.client.clone();
                let dir = self.location_dir();
                self.call(
                    async move { c.mcp_connect(&name, !connected, Some(&dir)).await },
                    |app, _| {
                        let d = app.location_dir();
                        app.fetch_catalog(&d, crate::store::Catalog::Mcp);
                    },
                );
            }
            ("export", "copy") | ("export", "export") => {
                let opts = match self.dialogs.last().map(|d| &d.body) {
                    Some(Body::Export(e)) => e.clone(),
                    _ => return,
                };
                self.export_session(opts, id == "copy");
            }
            ("settings", "key:left") => {
                if let Some(v) = v {
                    self.change_setting(&v, -1);
                }
            }
            ("settings", "key:right") => {
                if let Some(v) = v {
                    self.change_setting(&v, 1);
                }
            }
            _ => {}
        }
    }
}

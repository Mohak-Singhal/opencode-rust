//! Mouse events, pane hit-testing, and transcript link clicks.

use crate::app::{App, Route};
use crate::ui::dialog::{self, Body, DialogHit, Outcome};
use crate::ui::text::Click;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::json;

impl App {
    pub fn on_mouse(&mut self, m: MouseEvent) {
        if self.seek_mouse(m) {
            return;
        }
        if self.dialogs.is_empty() {
            match m.kind {
                // PiP title controls: a press is the click (fired on release over the same
                // control); dragging from a control moves nothing (upstream `on_control`).
                MouseEventKind::Down(MouseButton::Left)
                    if self
                        .pip_expand_rect
                        .is_some_and(|r| m.column == r.x && m.row == r.y)
                        || self
                            .pip_close_rect
                            .is_some_and(|r| m.column == r.x && m.row == r.y) =>
                {
                    self.pip_control_press = Some(
                        if self
                            .pip_expand_rect
                            .is_some_and(|r| m.column == r.x && m.row == r.y)
                        {
                            "media.pip.expand"
                        } else {
                            "media.pip.close"
                        },
                    );
                    return;
                }
                MouseEventKind::Drag(MouseButton::Left) if self.pip_control_press.is_some() => {
                    return;
                }
                MouseEventKind::Up(MouseButton::Left) if self.pip_control_press.is_some() => {
                    let command = self.pip_control_press.take().unwrap_or_default();
                    let over = (command == "media.pip.expand"
                        && self
                            .pip_expand_rect
                            .is_some_and(|r| m.column == r.x && m.row == r.y))
                        || (command == "media.pip.close"
                            && self
                                .pip_close_rect
                                .is_some_and(|r| m.column == r.x && m.row == r.y));
                    if over {
                        self.run_command(command, None);
                    }
                    return;
                }
                MouseEventKind::Down(MouseButton::Left)
                    if self.pip_rect.is_some_and(|rect| {
                        // The bottom chrome rows carry the PiP controls: a press there is a
                        // control press, not a drag (upstream: press on a control drags nothing).
                        m.column >= rect.x
                            && m.column < rect.right()
                            && m.row >= rect.y
                            && m.row < rect.bottom().saturating_sub(2)
                    }) =>
                {
                    if let Some(viewer) = self.pip_media.as_ref() {
                        self.pip_drag_origin = Some((m.column, m.row, viewer.pip_x, viewer.pip_y));
                        return;
                    }
                }
                MouseEventKind::Drag(MouseButton::Left) if self.pip_drag_origin.is_some() => {
                    if let (Some((x, y, origin_x, origin_y)), Some(viewer)) =
                        (self.pip_drag_origin, self.pip_media.as_mut())
                    {
                        viewer.pip_x = origin_x
                            .saturating_add(m.column as i16 - x as i16)
                            .clamp(-100, 100);
                        viewer.pip_y = origin_y
                            .saturating_add(m.row as i16 - y as i16)
                            .clamp(-100, 100);
                        self.dirty = true;
                    }
                    return;
                }
                MouseEventKind::Up(MouseButton::Left) if self.pip_drag_origin.take().is_some() => {
                    return;
                }
                _ => {}
            }
        }
        if self.dialogs.is_empty() && self.tab_mouse(m.kind, m.column, m.row) {
            return;
        }
        if self.dialogs.is_empty()
            && (self.terminal_visible().is_some()
                || (self.active_panel().is_some() && !self.panel_fullscreen()))
            && self.pane_mouse(m)
        {
            return;
        }
        match m.kind {
            // `DialogButtons`: hovering a button makes it the active one.
            MouseEventKind::Moved if self.dialogs.is_empty() => {
                // Hovering a video tile makes it the live-playing one.
                let hover = self.hits.iter().find_map(|(rect, click)| {
                    let (x, y) = (m.column, m.row);
                    if !(x >= rect.x
                        && x < rect.x + rect.width
                        && y >= rect.y
                        && y < rect.y + rect.height)
                    {
                        return None;
                    }
                    let Click::Custom(id) = click else {
                        return None;
                    };
                    let n: usize = id.strip_prefix(crate::ui::images::CLICK)?.parse().ok()?;
                    let (uris, _mentions, index, is_video) = self.image_hits.get(n)?;
                    (*is_video).then(|| uris.get(*index).cloned()).flatten()
                });
                if self.hover_video != hover {
                    self.hover_video = hover;
                    self.dirty = true;
                }
            }
            MouseEventKind::Moved if !self.dialogs.is_empty() => {
                let (x, y) = (m.column, m.row);
                let hit = self
                    .dialog_hits
                    .iter()
                    .find(|(r, _)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
                    .map(|(_, h)| h.clone());
                if let Some(DialogHit::Button(i)) = hit {
                    self.dialog_button_hover(i);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Scrim click: outside an overlay sidebar closes it.
                let scrim = self.dialogs.is_empty()
                    && self
                        .sidebar_rect
                        .is_some_and(|r| m.column < r.x && m.row >= r.y && m.row < r.y + r.height)
                    && self.session_id().is_some_and(|sid| {
                        let view = self.views.get(sid);
                        let rail = if self.vertical_tabs() {
                            self.rail_width()
                        } else {
                            0
                        };
                        view.is_some_and(|v| v.sidebar_float)
                            || (view.and_then(|v| v.sidebar_open) == Some(true)
                                && self.size.0.saturating_sub(rail) <= self.sidebar_width() + 78)
                    });
                if scrim {
                    if let Some(sid) = self.session_id().map(|s| s.to_string()) {
                        self.close_sidebar_float(&sid);
                        self.view(&sid).sidebar_open = Some(false);
                    }
                    self.dirty = true;
                    return;
                }
                self.selection_down(m.column, m.row)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.selection_drag(m.column, m.row);
            }
            MouseEventKind::Down(MouseButton::Right) => {
                self.selection_right_down();
            }
            MouseEventKind::Up(MouseButton::Left) if self.selection_up(m.column, m.row) => {}
            MouseEventKind::ScrollUp => {
                if let Some(d) = self.dialogs.last_mut().and_then(|d| d.sel()) {
                    d.move_by(-1);
                } else {
                    self.wheel_scroll(true);
                }
            }
            MouseEventKind::ScrollDown => {
                if let Some(d) = self.dialogs.last_mut().and_then(|d| d.sel()) {
                    d.move_by(1);
                } else {
                    self.wheel_scroll(false);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let (x, y) = (m.column, m.row);
                let inside = |r: &ratatui::layout::Rect| {
                    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
                };
                // `plainClick`: modified clicks are left to the terminal.
                let plain = m
                    .modifiers
                    .intersection(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
                    .is_empty();
                if !self.dialogs.is_empty() {
                    let hit = self
                        .dialog_hits
                        .iter()
                        .find(|(r, _)| inside(r))
                        .map(|(_, h)| h.clone());
                    match hit {
                        Some(DialogHit::SessionLink(id)) => {
                            if plain {
                                self.open_session_link(&id);
                            }
                        }
                        // The header's `esc` while typing a choice goes back to the answers.
                        Some(DialogHit::Close) if matches!(self.dialogs.last().map(|d| &d.body), Some(Body::Choice(c)) if c.editing) =>
                        {
                            self.dialog_outcome(Outcome::Close);
                        }
                        Some(DialogHit::Close) | Some(DialogHit::Ok) => self.close_dialog(),
                        Some(DialogHit::Option(i))
                            if matches!(
                                self.dialogs.last().map(|d| &d.body),
                                Some(Body::Choice(_))
                            ) =>
                        {
                            let r = match self.dialogs.last_mut().map(|d| &mut d.body) {
                                Some(Body::Choice(c)) => c.select(i),
                                _ => crate::ui::choice::ChoiceKey::None,
                            };
                            if let crate::ui::choice::ChoiceKey::Submit(v) = r {
                                self.dialog_outcome(Outcome::Submit(
                                    serde_json::to_string(&v).unwrap_or_default(),
                                ));
                            }
                        }
                        Some(DialogHit::Option(i)) => {
                            let v = self.dialogs.last_mut().and_then(|d| d.sel()).and_then(|s| {
                                s.move_to(i);
                                s.selected_value()
                            });
                            if let Some(v) = v {
                                self.dialog_outcome(Outcome::Select(v));
                            }
                        }
                        Some(DialogHit::Action(a)) => {
                            let v = self
                                .dialogs
                                .last_mut()
                                .and_then(|d| d.sel())
                                .and_then(|s| s.selected_value());
                            self.dialog_outcome(Outcome::Action(a, v));
                        }
                        Some(DialogHit::Confirm(_)) => self.close_dialog(),
                        Some(DialogHit::Button(i)) => {
                            self.dialog_button_hover(i);
                            if matches!(
                                self.dialogs.last().map(|d| &d.body),
                                Some(Body::Confirm { .. })
                            ) {
                                self.dialog_outcome(Outcome::Confirm(i == 1));
                            } else if self
                                .dialogs
                                .last()
                                .is_some_and(|d| d.purpose == super::super::update::PURPOSE)
                            {
                                self.update_button(i);
                            }
                        }
                        None => {
                            if self.dialog_rect.is_some_and(|r| !inside(&r)) {
                                self.close_dialog();
                            }
                        }
                    }
                    self.dirty = true;
                    return;
                }
                let hit = self
                    .hits
                    .iter()
                    .find(|(r, _)| inside(r))
                    .map(|(_, c)| c.clone());
                match hit {
                    Some(Click::SessionLink(_)) if !plain => {}
                    Some(c) => self.on_click(c),
                    None => {}
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn pane_mouse(&mut self, m: MouseEvent) -> bool {
        let r = self.terminal_rect;
        let (x, y) = (m.column, m.row);
        let in_term = x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        let on_handle = x + 1 == r.x && y >= r.y && y < r.bottom();
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) if on_handle => {
                self.resizing = Some(super::super::tabs::Resizing::Pane);
                return true;
            }
            MouseEventKind::Drag(MouseButton::Left)
                if self.resizing == Some(super::super::tabs::Resizing::Pane) =>
            {
                let w = self.size.0.saturating_sub(x + 1);
                self.pane_pref = Some(w.max(1));
                self.dirty = true;
                return true;
            }
            MouseEventKind::Up(MouseButton::Left)
                if self.resizing == Some(super::super::tabs::Resizing::Pane) =>
            {
                self.resizing = None;
                let w = self.pane_pref;
                self.keyed.update("layout", move |v| {
                    if !v.is_object() {
                        *v = serde_json::json!({});
                    }
                    v["paneWidth"] = serde_json::json!(w);
                });
                return true;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.right_focus = in_term;
                self.dirty = true;
                // A panel takes the focus and still handles the click itself.
                if self.active_panel().is_some() {
                    return false;
                }
                if in_term
                    && let Some(p) = self.terminal_visible()
                    && let Some(st) = self.terminal_states.get_mut(&p)
                {
                    st.interact();
                }
                return in_term;
            }
            _ => {}
        }
        false
    }

    /// The `/btw` answer follows its session links' labels (and loads the sessions it mentions).
    pub(in crate::app) fn refresh_btw_links(&mut self) {
        let mut wanted: Vec<String> = Vec::new();
        for i in 0..self.dialogs.len() {
            let d = &self.dialogs[i];
            if d.purpose != "btw-answer" {
                continue;
            }
            let used: Vec<(String, Option<String>)> =
                serde_json::from_value(d.data["links"].clone()).unwrap_or_default();
            wanted.extend(
                used.iter()
                    .filter(|(_, l)| l.is_none())
                    .map(|(id, _)| id.clone()),
            );
            if used
                .iter()
                .all(|(id, label)| self.session_link_label(id) == *label)
            {
                continue;
            }
            let field = |k: &str| {
                d.data
                    .get(k)
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let (question, answer) = (field("question"), field("answer"));
            let copied = d
                .data
                .get("copied")
                .and_then(|c| c.as_bool())
                .unwrap_or(false);
            let scroll = match &d.body {
                Body::Text(td) => td.scroll,
                _ => 0,
            };
            let mut nd = super::super::commands::btw_answer(self, &question, &answer, copied);
            if let Some(td) = nd.text_body() {
                td.scroll = scroll;
            }
            self.dialogs[i] = nd;
            self.dirty = true;
        }
        self.lookup_session_links(&wanted);
    }

    /// A session link was clicked: close any dialogs and open the session.
    pub fn open_session_link(&mut self, id: &str) {
        while !self.dialogs.is_empty() {
            self.close_dialog();
        }
        self.navigate(Route::Session(id.to_string()));
    }

    pub fn on_click(&mut self, c: Click) {
        if let Click::SessionLink(id) = &c {
            let id = id.clone();
            self.open_session_link(&id);
            return;
        }
        if matches!(&c, Click::Custom(x) if x == super::super::view::TOAST_CLICK) {
            let action = self.toast.take().and_then(|t| t.action);
            if !self.toast_queue.is_empty() {
                let next = self.toast_queue.remove(0);
                self.toast(next);
            }
            if let Some((_, command)) = action {
                self.run_command(&command, None);
            }
            self.dirty = true;
            return;
        }
        if let Click::Custom(x) = &c
            && let Some(n) = x.strip_prefix(crate::ui::images::CLICK)
        {
            let n = n.to_string();
            self.image_click(&n);
            return;
        }
        if let Click::Custom(x) = &c
            && let Some(url) = x.strip_prefix("open-url:")
        {
            let _ = super::super::integration::open_url(url);
            return;
        }
        if let Click::Custom(x) = &c
            && x.starts_with("diff.")
        {
            let x = x.clone();
            self.diff_click(&x);
            return;
        }
        if let Click::Custom(x) = &c
            && let Some(what) = x.strip_prefix("onboarding:")
        {
            let what = what.to_string();
            self.onboarding_click(&what);
            return;
        }
        if matches!(&c, Click::Custom(x) if x == "sidebar.float") {
            self.run_command("session.sidebar.toggle", Some("float".into()));
            return;
        }
        if let Click::Custom(x) = &c
            && let Some(tab) = x.strip_prefix(super::super::view::LIVE_CLICK)
        {
            let tab = tab.to_string();
            self.run_command("session.child.first", Some(tab));
            return;
        }
        if let Click::Custom(x) = &c
            && let Some(tab) = x.strip_prefix(super::super::composer::TAB_CLICK)
        {
            let tab = tab.to_string();
            self.composer_tab_click(&tab);
            return;
        }
        if matches!(&c, Click::Custom(x) if x == super::super::goal::CLICK) {
            self.goal_click();
            return;
        }
        if matches!(&c, Click::Custom(x) if x == "location.move") {
            self.recover_location();
            return;
        }
        if matches!(&c, Click::Custom(x) if x == super::super::sidebar_todo::TOGGLE) {
            self.toggle_sidebar_todo();
            return;
        }
        let Some(sid) = self.session_id().map(|s| s.to_string()) else {
            if let Click::Custom(x) = c {
                self.run_command(&x, None);
            }
            return;
        };
        let toggle = |app: &mut App, key: String, default: bool| {
            let v = app.view(&sid);
            let cur = v.expanded.get(&key).copied().unwrap_or(default);
            v.expanded.insert(key, !cur);
        };
        match c {
            Click::ToggleGroup(id) => {
                let default = self.config.verbosity() == "high"
                    && (id.contains("\"exploration\"") || id.contains("\"instructions\""));
                toggle(self, id, default);
            }
            Click::ToggleTool(id) => toggle(self, id, false),
            Click::ToggleError(id) => toggle(self, format!("error:{id}"), false),
            Click::ToggleThinking(id) => toggle(self, id, false),
            Click::OpenMessage(id) => {
                let opts = [
                    ("Jump to", "jump", "view message in session"),
                    ("Revert", "revert", "undo messages and file changes"),
                    ("Copy", "copy", "message text to clipboard"),
                    ("Fork", "fork", "create a new session"),
                ]
                .iter()
                .map(|(t, v, d)| dialog::Opt::new(*t, *v).desc(*d))
                .collect();
                let mut d = dialog::Dialog::select(
                    "message",
                    dialog::Select::new("Message Actions", opts),
                    dialog::Size::Medium,
                );
                d.data = json!(id);
                self.open_dialog(d);
            }
            Click::PendingSteer(id) => {
                let opts = vec![
                    dialog::Opt::new("Move to queue", "queue"),
                    dialog::Opt::new("Delete", "cancel"),
                ];
                let mut d = dialog::Dialog::select(
                    "pending",
                    dialog::Select::new("Pending steer", opts),
                    dialog::Size::Medium,
                );
                d.data = json!(id);
                self.open_dialog(d);
            }
            Click::Navigate(id) => self.navigate(Route::Session(id)),
            Click::Execute(message, tool) => self.open_execute(&message, &tool),
            Click::RevertClear => {
                let c = self.client.clone();
                self.call(async move { c.revert_clear(&sid).await }, |_, _| {});
            }
            Click::JumpBottom => self.view(&sid).scroll_from_bottom = 0,
            Click::QueuedDialog => {
                self.run_command("session.queued_prompts", None);
            }
            Click::ShellOutput(_) | Click::SessionLink(_) => {}
            Click::Custom(x) => {
                self.run_command(&x, None);
            }
        }
        self.dirty = true;
    }
}

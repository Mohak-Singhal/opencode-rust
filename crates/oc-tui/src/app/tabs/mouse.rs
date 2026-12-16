//! Tab mouse handling and rail width persistence.

use super::{Resizing, SESSION_SIDEBAR_WIDTH, clamp_rail};
use crate::app::{App, Route};
use ratatui::layout::Rect;

impl App {
    /// Mouse handling for tabs/menu; returns true when consumed.
    pub fn tab_mouse(&mut self, kind: crossterm::event::MouseEventKind, x: u16, y: u16) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};
        let inside = |r: &Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
        if let Some(m) = self.tab_menu.clone() {
            let rect = self.tab_menu_rect(&m);
            match kind {
                MouseEventKind::Moved => {
                    let row = if inside(&rect) {
                        Some((y - rect.y) as usize)
                    } else {
                        None
                    };
                    let items = self.tab_menu_items(&m);
                    if let Some(menu) = self.tab_menu.as_mut() {
                        menu.selected = row.filter(|r| items.get(*r).is_some_and(|(_, a)| *a));
                    }
                }
                MouseEventKind::Down(MouseButton::Left) if !inside(&rect) => self.tab_menu = None,
                MouseEventKind::Down(MouseButton::Right) => self.tab_menu = None,
                MouseEventKind::Up(MouseButton::Left) if inside(&rect) => {
                    self.tab_menu_run((y - rect.y) as usize)
                }
                _ => {}
            }
            self.dirty = true;
            return true;
        }
        // Hidden rail: a click on the left edge brings the tabs back.
        if self.tabs_hidden && matches!(kind, MouseEventKind::Down(MouseButton::Left)) && x == 0 {
            self.toggle_tabs();
            return true;
        }
        // Rail resize.
        if self.vertical_tabs() {
            let w = self.rail_width();
            match kind {
                MouseEventKind::Down(MouseButton::Left) if x + 1 >= w && x <= w => {
                    let now = std::time::Instant::now();
                    if self
                        .last_handle_click
                        .is_some_and(|t| now.duration_since(t).as_millis() < 300)
                    {
                        self.rail_pref = SESSION_SIDEBAR_WIDTH;
                        self.save_rail_width();
                        self.last_handle_click = None;
                    } else {
                        self.last_handle_click = Some(now);
                        self.resizing = Some(Resizing::Rail);
                    }
                    self.dirty = true;
                    return true;
                }
                MouseEventKind::Drag(MouseButton::Left)
                    if self.resizing == Some(Resizing::Rail) =>
                {
                    self.rail_pref = clamp_rail(x + 1, self.size.0);
                    self.dirty = true;
                    return true;
                }
                MouseEventKind::Up(MouseButton::Left) if self.resizing == Some(Resizing::Rail) => {
                    self.resizing = None;
                    self.save_rail_width();
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
        }
        // Sidebar resize: the handle sits on the docked sidebar's inner edge,
        // or at the right screen edge while hidden. Dragging past <18 hides;
        // dragging out from the edge shows (upstream sidebar_rules).
        {
            let rail = if self.vertical_tabs() {
                self.rail_width()
            } else {
                0
            };
            let docked = self.sidebar_visible()
                && self.size.0.saturating_sub(rail) > self.sidebar_width() + 78;
            let handle_x = if docked {
                self.sidebar_rect.map(|r| r.x)
            } else if !self.sidebar_visible() {
                Some(self.size.0.saturating_sub(1))
            } else {
                None
            };
            match kind {
                MouseEventKind::Down(MouseButton::Left) if handle_x.is_some_and(|hx| x == hx) => {
                    let now = std::time::Instant::now();
                    if docked
                        && self
                            .last_handle_click
                            .is_some_and(|t| now.duration_since(t).as_millis() < 300)
                    {
                        self.sidebar_pref = SESSION_SIDEBAR_WIDTH;
                        self.save_sidebar_width();
                        self.last_handle_click = None;
                    } else {
                        self.last_handle_click = Some(now);
                        self.resizing = Some(Resizing::Sidebar);
                        self.sidebar_drag_hide = false;
                    }
                    self.dirty = true;
                    return true;
                }
                MouseEventKind::Drag(MouseButton::Left)
                    if self.resizing == Some(Resizing::Sidebar) =>
                {
                    let raw = self.size.0.saturating_sub(x);
                    if raw < 18 {
                        self.sidebar_drag_hide = true;
                    } else {
                        self.sidebar_drag_hide = false;
                        self.sidebar_pref = crate::app::tabs::clamp_sidebar_width(raw, self.size.0);
                        if !docked {
                            // Dragging out from the edge shows the sidebar.
                            self.keyed.update("layout", |v| {
                                if !v.is_object() {
                                    *v = serde_json::json!({});
                                }
                                v["sidebar"] = serde_json::json!("auto");
                            });
                            if let Some(sid) = self.session_id().map(|s| s.to_string()) {
                                self.view(&sid).sidebar_open = Some(true);
                            }
                        }
                    }
                    self.dirty = true;
                    return true;
                }
                MouseEventKind::Up(MouseButton::Left)
                    if self.resizing == Some(Resizing::Sidebar) =>
                {
                    self.resizing = None;
                    if self.sidebar_drag_hide {
                        self.sidebar_drag_hide = false;
                        self.keyed.update("layout", |v| {
                            if !v.is_object() {
                                *v = serde_json::json!({});
                            }
                            v["sidebar"] = serde_json::json!("hide");
                        });
                        if let Some(sid) = self.session_id().map(|s| s.to_string()) {
                            self.view(&sid).sidebar_open = Some(false);
                        }
                    } else {
                        self.save_sidebar_width();
                    }
                    self.dirty = true;
                    return true;
                }
                _ => {}
            }
        }
        let hit = self.tab_hits.iter().find(|(r, _)| inside(r)).cloned();
        let Some((rect, id)) = hit else { return false };
        match kind {
            MouseEventKind::Down(MouseButton::Right) => {
                if id.as_deref() != Some("__search__") {
                    self.open_tab_menu(x, y, id);
                }
            }
            MouseEventKind::Down(MouseButton::Middle) => {
                if let Some(id) = id.filter(|i| i != "__search__") {
                    self.close_tab(&id);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => match id.as_deref() {
                Some("__search__") => {
                    self.run_command("session.list", None);
                }
                Some(id) => {
                    let id = id.to_string();
                    self.navigate(Route::Session(id));
                }
                None => {
                    self.run_command("session.new", None);
                }
            },
            _ => return inside(&rect) && matches!(kind, MouseEventKind::Down(_)),
        }
        self.dirty = true;
        true
    }

    pub fn save_sidebar_width(&self) {
        let w = self.sidebar_pref;
        self.keyed.update("layout", move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            v["sidebarWidth"] = serde_json::json!(w);
        });
    }

    pub fn save_rail_width(&self) {
        let w = self.rail_pref;
        self.keyed.update("layout", move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            v["verticalTabsWidth"] = serde_json::json!(w);
        });
    }
}

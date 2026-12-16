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

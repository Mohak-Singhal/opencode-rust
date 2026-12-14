//! Tab context menu: items, drawing, opening, keys and actions.

use super::{NEW_SESSION_TAB_TITLE, TabMenu};
use crate::app::{App, Route, Toast};
use crate::theme::Theme;
use crate::ui::text::*;
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

impl App {
    // ---- context menu ------------------------------------------------------

    /// Menu rows: (title, actionable).
    pub fn tab_menu_items(&self, m: &TabMenu) -> Vec<(String, bool)> {
        match &m.session {
            Some(_) => vec![
                (NEW_SESSION_TAB_TITLE.into(), true),
                ("Rename".into(), true),
                ("Copy session ID".into(), true),
                ("Close".into(), true),
            ],
            None => {
                let mut v = vec![("Recently closed tabs".to_string(), false)];
                let closed: Vec<(String, bool)> = self
                    .closed_tabs
                    .iter()
                    .rev()
                    .take(10)
                    .map(|id| {
                        (
                            self.store
                                .session(id)
                                .and_then(|s| s.title.clone())
                                .filter(|t| !t.is_empty())
                                .unwrap_or_else(|| "Untitled session".into()),
                            true,
                        )
                    })
                    .collect();
                if closed.is_empty() {
                    v.push(("No recently closed tabs".into(), false));
                }
                v.extend(closed);
                v
            }
        }
    }

    pub(super) fn tab_menu_rect(&self, m: &TabMenu) -> Rect {
        let items = self.tab_menu_items(m);
        let (tw, th) = self.size;
        let w = (items
            .iter()
            .map(|(t, _)| 50.min(sw(t) + 2))
            .max()
            .unwrap_or(0)
            .max(20) as u16)
            .min(tw);
        let h = (items.len() as u16).min(th);
        let top = (m.y + 1).min(th.saturating_sub(h));
        let left = m.x.min(tw.saturating_sub(w));
        Rect::new(left, top, w, h)
    }

    pub fn draw_tab_menu(&mut self, buf: &mut Buffer, _area: Rect, t: &Theme) {
        let Some(m) = self.tab_menu.clone() else {
            return;
        };
        let rect = self.tab_menu_rect(&m);
        fill(buf, rect, t.background.raised.base.tui());
        for (i, (title, actionable)) in self.tab_menu_items(&m).iter().enumerate() {
            let y = rect.y + i as u16;
            if y >= rect.bottom() {
                break;
            }
            let hovered = *actionable && m.selected == Some(i);
            let bg = if hovered {
                t.background.raised.high
            } else {
                t.background.raised.base
            };
            fill(buf, Rect::new(rect.x, y, rect.width, 1), bg.tui());
            let c = if *actionable {
                t.text.base
            } else {
                t.text.muted
            };
            put(
                buf,
                rect.x + 1,
                y,
                &locale::truncate_width(title, rect.width.saturating_sub(2) as usize),
                fg(c).bg(bg.tui()),
                rect.width.saturating_sub(2) as usize,
            );
        }
    }

    pub fn open_tab_menu(&mut self, x: u16, y: u16, session: Option<String>) {
        self.tab_menu = Some(TabMenu {
            x,
            y,
            session,
            selected: None,
        });
        self.dirty = true;
    }

    /// Run a menu row.
    pub fn tab_menu_run(&mut self, index: usize) {
        let Some(m) = self.tab_menu.take() else {
            return;
        };
        let items = self.tab_menu_items(&m);
        if !items.get(index).is_some_and(|(_, a)| *a) {
            self.tab_menu = Some(m);
            return;
        }
        match &m.session {
            Some(id) => match index {
                0 => {
                    self.navigate(Route::Home);
                }
                1 => {
                    let title = self
                        .store
                        .session(id)
                        .map(|s| s.display_title())
                        .unwrap_or_default();
                    let mut d = crate::ui::dialog::Dialog::new(
                        "rename",
                        crate::ui::dialog::Body::Prompt(crate::ui::dialog::PromptDialog::new(
                            "Rename session",
                            "Session title",
                            &title,
                        )),
                    );
                    d.data = serde_json::json!(id);
                    self.open_dialog(d);
                }
                2 => {
                    crate::clipboard::write(id);
                    self.toast(Toast::new("info", "Session ID copied to clipboard"));
                }
                _ => {
                    let id = id.clone();
                    self.close_tab(&id);
                }
            },
            None => {
                let closed: Vec<String> = self.closed_tabs.iter().rev().take(10).cloned().collect();
                if let Some(id) = closed.get(index.saturating_sub(1)).cloned() {
                    self.closed_tabs.retain(|c| *c != id);
                    self.navigate(Route::Session(id));
                }
            }
        }
        self.dirty = true;
    }

    /// Keys while the tab menu is open (`menu` mode).
    pub fn tab_menu_key(&mut self, name: &str, ctrl: bool) -> bool {
        let Some(m) = self.tab_menu.clone() else {
            return false;
        };
        let items = self.tab_menu_items(&m);
        let actionable: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, (_, a))| *a)
            .map(|(i, _)| i)
            .collect();
        match (name, ctrl) {
            ("escape", _) | ("c", true) => self.tab_menu = None,
            ("down", false) | ("up", false) => {
                if actionable.is_empty() {
                    return true;
                }
                let cur = m
                    .selected
                    .and_then(|s| actionable.iter().position(|x| *x == s));
                let next = match (cur, name) {
                    (None, "down") => 0,
                    (None, _) => actionable.len() - 1,
                    (Some(c), "down") => (c + 1) % actionable.len(),
                    (Some(c), _) => (c + actionable.len() - 1) % actionable.len(),
                };
                if let Some(menu) = self.tab_menu.as_mut() {
                    menu.selected = Some(actionable[next]);
                }
            }
            ("return", false) => {
                if let Some(s) = m.selected {
                    self.tab_menu_run(s);
                }
            }
            _ => {}
        }
        self.dirty = true;
        true
    }
}

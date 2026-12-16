//! `run_command` helpers for the side panes: focus, terminal toggle and picker, sidebar.

use crate::app::App;
use crate::ui::dialog::{Dialog, Opt, Select, Size};

impl App {
    /// Focus the left or right pane; false when there is no right pane or a dialog is open.
    pub(super) fn focus_pane(&mut self, id: &str) -> bool {
        let panel = self.active_panel().is_some();
        if (self.terminal_visible().is_none() && !panel) || !self.dialogs.is_empty() {
            return false;
        }
        // A full-screen panel has no session pane beside it to focus.
        if id == "pane.focus.left" && self.panel_fullscreen() {
            return false;
        }
        self.right_focus = id == "pane.focus.right";
        if panel {
            self.dirty = true;
            return true;
        }
        if self.right_focus
            && let Some(p) = self.terminal_visible()
            && let Some(st) = self.terminal_states.get_mut(&p)
        {
            st.interact();
        }
        true
    }

    /// Hide the visible terminal, or show the selected (or first, or a new) one.
    pub(super) fn toggle_terminal(&mut self, s: &str) {
        if self.active_panel().is_some() && self.terminal_visible().is_some() {
            self.close_panel();
        }
        if self.terminal_visible().is_some() && self.active_panel().is_none() {
            self.terminal_open = false;
            self.right_focus = false;
        } else {
            self.terminal_open = true;
            let (list, selected) = self.session_terminals(s);
            match selected.or_else(|| {
                list.first()
                    .and_then(|t| t.get("id").and_then(|x| x.as_str()).map(|x| x.to_string()))
            }) {
                Some(p) => self.select_terminal(s, Some(&p)),
                None => self.new_terminal(s),
            }
        }
    }

    /// The `Terminals` picker: the session's terminals plus `+ New terminal`.
    pub(super) fn open_terminal_select(&mut self, s: &str) {
        if self.panel_fullscreen() {
            self.close_panel();
        }
        let (list, selected) = self.session_terminals(s);
        let mut opts: Vec<Opt> = list
            .iter()
            .filter_map(|t| {
                let id = t.get("id")?.as_str()?.to_string();
                let title = t
                    .get("foregroundProcess")
                    .and_then(|x| x.as_str())
                    .or(t.get("title").and_then(|x| x.as_str()))
                    .unwrap_or("Terminal")
                    .to_string();
                Some(Opt::new(title, id))
            })
            .collect();
        opts.push(Opt::new("+ New terminal", "new"));
        let mut sel = Select::new("Terminals", opts);
        sel.render_filter = false;
        sel.current = selected;
        self.open_dialog(Dialog::select("terminal", sel, Size::Medium));
    }

    pub(super) fn toggle_sidebar(&mut self, s: &str, float: bool) {
        self.terminal_open = false;
        self.right_focus = false;
        let floating = self.views.get(s).is_some_and(|v| v.sidebar_float);
        if float {
            // From the footer indicator: float a hidden sidebar as an overlay
            // at any width; a second click (or a docked sidebar) toggles normally.
            if floating {
                // Mid-slide-out, a click reverses back in from here.
                let closing = self.views.get(s).and_then(|v| v.sidebar_float_closing);
                if let Some((from, start)) = closing {
                    let now = std::time::Instant::now();
                    let current = crate::app::commands::helpers::slide_step(start, now, from, 0.0);
                    let view = self.view(s);
                    view.sidebar_float_closing = None;
                    let back = ((1.0 - current) * 96.0) as u64;
                    view.sidebar_float_since = Some(now - std::time::Duration::from_millis(back));
                    return;
                }
                self.close_sidebar_float(s);
                return;
            }
            let rail = if self.vertical_tabs() {
                self.rail_width()
            } else {
                0
            };
            let docked_wide = self.sidebar_visible()
                && self.active_panel().is_none()
                && self.size.0.saturating_sub(rail) > self.sidebar_width() + 78;
            if !docked_wide {
                let view = self.view(s);
                view.sidebar_float = true;
                view.sidebar_float_since = Some(std::time::Instant::now());
                return;
            }
        }
        if floating {
            self.close_sidebar_float(s);
            return;
        }
        let visible = self.sidebar_visible() && self.active_panel().is_none();
        if !visible && self.active_panel().is_some() {
            self.close_panel();
        }
        self.view(s).sidebar_open = Some(!visible);
        // Showing/hiding is layout, kept beside the tabs' widths, not a config edit.
        let value = if visible { "hide" } else { "auto" };
        self.keyed.update("layout", move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            v["sidebar"] = serde_json::json!(value);
        });
    }
}

//! Terminal pane drawing, key routing and width.

use super::keys::encode_key;
use super::palette::render_screen;
use crate::app::App;
use crate::keymap::Stroke;
use crate::theme::Theme;
use crate::ui::text::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

impl App {
    /// Draw the terminal pane into `area` (box bg raised.base, terminal at left=1).
    pub fn draw_terminal(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
        pty: &str,
    ) -> Option<(u16, u16)> {
        fill(buf, area, t.background.raised.base.tui_or_reset());
        let dark = self.themes.effective_mode() == crate::theme::Mode::Dark;
        let focused = self.right_focus;
        let st = self.terminal_states.get_mut(pty)?;
        if let Some(f) = &st.failure {
            put(
                buf,
                area.x,
                area.y,
                f,
                fg(t.text.feedback.error.base).bg(t.background.raised.base.tui_or_reset()),
                area.width as usize,
            );
            return None;
        }
        let cols = area.width.saturating_sub(2).max(1);
        let rows = area.height.max(1);
        if st.size != (cols, rows) {
            st.size = (cols, rows);
            if st.controller && st.restored {
                st.interact();
            }
        }
        let inner = Rect::new(
            area.x + 1,
            area.y,
            area.width.saturating_sub(1),
            area.height,
        );
        render_screen(buf, inner, st.parser.screen(), t, dark, focused)
    }

    /// Forward a key to the focused terminal; false when not applicable.
    pub fn terminal_key(&mut self, s: &Stroke) -> bool {
        if !self.right_focus || self.terminal_visible().is_none() {
            return false;
        }
        if self.keybinds.is_leader(s) || !self.pending_keys.is_empty() {
            return false;
        }
        let Some(pty) = self.terminal_visible() else {
            return false;
        };
        let Some(bytes) = encode_key(s) else {
            return true;
        };
        if let Some(st) = self.terminal_states.get_mut(&pty) {
            st.input(&bytes);
        }
        true
    }

    /// The visible terminal of the current session, if any.
    pub fn terminal_visible(&self) -> Option<String> {
        if !self.terminal_open {
            return None;
        }
        let sid = self.session_id()?;
        self.session_terminals(sid).1
    }

    pub fn pane_width(&self, available: u16) -> u16 {
        let half = (available / 2).max(1);
        let w = self.pane_pref.unwrap_or(half);
        // `clampSessionPaneWidth`: max(min(24, half), min(w, max(half, total - 44))).
        24.min(half)
            .max(w.min(half.max(available.saturating_sub(44))))
    }
}

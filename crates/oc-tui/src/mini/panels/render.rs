//! Rendering of a panel: search row, list, and footer.

use super::{Panel, PanelAction, PanelData, PanelKind, count_label, panel_pad};
use crate::mini::cell::{Buffer, Color, StyledChunk, attr};
use crate::mini::menu::{FOOTER_COMPACT_WIDTH, MenuItem, MenuView, footer_menu_text};
use crate::mini::theme::FooterTheme;
use crate::mini::types::Delivery;
use crate::util::locale::{self, width as sw};

impl Panel {
    /// `PanelShell` + `RunFooterMenu` at row `y`. Returns the input cursor (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        y: usize,
        width: usize,
        term_height: usize,
        theme: &FooterTheme,
        d: &PanelData,
        mono: bool,
    ) -> (usize, usize) {
        let layout = self.layout(term_height);
        let items = self.items(d);
        let total = self.entries(d).len();
        let query = self.query();
        let (title, count_visible, hint, background, empty) = match self.kind {
            PanelKind::Command => ("Commands", false, None, true, "No results found"),
            PanelKind::Agent => ("Select agent", true, None, true, "No agents found"),
            PanelKind::Variant => ("Select variant", true, None, true, "No results found"),
            PanelKind::Settings => (
                "Settings",
                false,
                Some("left/right change".to_string()),
                true,
                "No settings found",
            ),
            PanelKind::Subagent => (
                "Select subagent",
                true,
                Some(format!(
                    "tab show {}",
                    if self.active { "inactive" } else { "active" }
                )),
                true,
                "No subagents found",
            ),
            PanelKind::Queued => {
                let enter = if items.get(self.menu.selected as usize).is_some_and(|e| matches!(&e.action, PanelAction::PickQueued(q) if q.delivery == Delivery::Steer)) { "enter queue" } else { "enter steer" };
                let mut parts = vec![enter.to_string()];
                if !d.delete_shortcut.is_empty() {
                    parts.push(format!("{} delete", d.delete_shortcut));
                }
                if !d.undo_shortcut.is_empty() {
                    parts.push(format!("{} undo", d.undo_shortcut));
                }
                (
                    "Pending prompts",
                    true,
                    Some(parts.join(" · ")),
                    true,
                    "No pending prompts",
                )
            }
            PanelKind::Model => (
                "Select model",
                true,
                None,
                false,
                if d.providers.is_some() {
                    "No results found"
                } else {
                    "Models loading"
                },
            ),
        };
        let pad = if width < FOOTER_COMPACT_WIDTH {
            1
        } else {
            panel_pad(mono)
        };
        let bg = if background {
            theme.shade
        } else {
            Color::TRANSPARENT
        };
        let mut row = y;
        let fill = |buf: &mut Buffer, r: usize| buf.fill_rect(0, r as i32, width as i32, 1, bg);
        if !layout.compact {
            fill(buf, row);
            row += 1;
        }
        // Header.
        fill(buf, row);
        let hw = width.saturating_sub(pad * 2 + 4);
        let title_text = footer_menu_text(title, hw, mono);
        let count = count_label(items.len(), total, &query);
        let show_count = count_visible && sw(title) + sw(&count) < hw;
        let hint = hint
            .filter(|h| sw(title) + if show_count { sw(&count) + 1 } else { 0 } + sw(h) + 3 <= hw);
        let mut x = pad;
        buf.draw_chunks(
            x as i32,
            row as i32,
            &[StyledChunk {
                text: title_text.clone(),
                fg: theme.text,
                bg: Color::TRANSPARENT,
                attrs: attr::BOLD,
            }],
            width.saturating_sub(x),
        );
        x += sw(&title_text);
        if show_count {
            let c = format!(" {count}");
            buf.draw_chunks(
                x as i32,
                row as i32,
                &[StyledChunk::plain(c.clone(), theme.muted)],
                width.saturating_sub(x),
            );
        }
        let right = format!(
            "{}esc",
            hint.map(|h| format!("{h} {} ", if mono { "-" } else { "·" }))
                .unwrap_or_default()
        );
        let rx = width.saturating_sub(pad + sw(&right));
        buf.draw_chunks(
            rx as i32,
            row as i32,
            &[StyledChunk::plain(right, theme.muted)],
            width.saturating_sub(rx),
        );
        row += 1;
        if !layout.compact {
            fill(buf, row);
            row += 1;
        }
        // Search input.
        fill(buf, row);
        let iw = width.saturating_sub(pad * 2).max(1);
        let field_bg = if background {
            theme.formfield_focused_bg
        } else {
            Color::TRANSPARENT
        };
        let field_fg = if background {
            theme.formfield_focused_text
        } else {
            theme.formfield_text
        };
        buf.fill_rect(pad as i32, row as i32, iw as i32, 1, field_bg);
        let cursor_col = self.input.cursor_offset();
        let scroll = if cursor_col >= iw {
            cursor_col + 1 - iw
        } else {
            0
        };
        if query.is_empty() {
            buf.draw_chunks(
                pad as i32,
                row as i32,
                &[StyledChunk {
                    text: "Search".into(),
                    fg: theme.muted,
                    bg: field_bg,
                    attrs: 0,
                }],
                iw,
            );
        } else {
            let visible = locale::take_width(&super::super::util::skip_width(&query, scroll), iw);
            buf.draw_chunks(
                pad as i32,
                row as i32,
                &[StyledChunk {
                    text: visible,
                    fg: field_fg,
                    bg: field_bg,
                    attrs: 0,
                }],
                iw,
            );
        }
        let cursor = (pad + cursor_col - scroll, row);
        row += 1;
        if !layout.compact {
            fill(buf, row);
            row += 1;
        }
        // Menu.
        let menu_items: Vec<MenuItem> = if self.kind == PanelKind::Model
            && (!query.trim().is_empty()
                || (layout.compact
                    && items
                        .iter()
                        .map(|i| &i.provider_id)
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        > 1))
        {
            items
                .iter()
                .map(|e| MenuItem {
                    footer: Some(e.provider_name.clone()),
                    footer_tone: None,
                    ..e.item.clone()
                })
                .collect()
        } else {
            items.iter().map(|e| e.item.clone()).collect()
        };
        let rows = match self.kind {
            PanelKind::Subagent | PanelKind::Queued => self.menu.rows(items.len(), layout.limit),
            _ => layout.limit,
        };
        let grouped = matches!(
            self.kind,
            PanelKind::Command | PanelKind::Settings | PanelKind::Model
        ) && query.trim().is_empty();
        let mut view = MenuView::new(&menu_items, self.menu, rows);
        view.limit = layout.limit;
        view.compact = layout.compact;
        view.empty = Some(empty);
        view.border = false;
        view.padding_left = panel_pad(mono);
        view.padding_right = panel_pad(mono);
        view.grouped = grouped;
        view.background = background;
        view.header_color = Some(theme.muted);
        view.mono = mono;
        view.group_offset = self.group_offset;
        if grouped {
            self.group_offset = view.next_group_offset(self.prev_selected);
            view.group_offset = self.group_offset;
        }
        self.prev_selected = self.menu.selected;
        view.render(buf, row, width, theme);
        row += rows;
        if !layout.compact && !mono && background {
            buf.draw_chunks(
                0,
                row as i32,
                &[StyledChunk::plain("▀".repeat(width), theme.shade)],
                width,
            );
        }
        cursor
    }
}

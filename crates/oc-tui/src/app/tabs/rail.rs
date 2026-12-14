//! Vertical tab rail drawing.

use super::{NEW_SESSION_TAB_TITLE, Resizing, SESSION_TABS_COMPACT_BREAKPOINT, title_fade};
use crate::app::App;
use crate::theme::{Theme, tint};
use crate::ui::text::*;
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

impl App {
    pub(super) fn draw_rail(&mut self, buf: &mut Buffer, area: Rect, t: &Theme, delta: f64) {
        let bg = t.background.raised.base;
        fill(buf, area, bg.tui());
        let w = area.width;
        let compact = w < SESSION_TABS_COMPACT_BREAKPOINT;
        let current_root = self.session_id().map(|s| self.store.root(s));
        let new_tab = current_root.is_none();
        let n = self.tabs.len();
        let num_w = 2.max(n.to_string().len());
        let selected_bg = t.background.action.primary.selected;
        let stride: u16 = if compact { 2 } else { 3 };
        let mut y = area.y + 1;
        if compact {
            let x = area.x + (w.saturating_sub(1)) / 2;
            put(
                buf,
                x,
                y,
                "⌕",
                fg(t.text.action.secondary.base).bg(bg.tui()),
                1,
            );
            self.tab_hits
                .push((Rect::new(area.x, y, w, 1), Some("__search__".into())));
            y += 2;
        }
        // Keep the active tab in view.
        let active = if new_tab {
            n
        } else {
            self.tabs
                .iter()
                .position(|id| Some(id) == current_root.as_ref())
                .unwrap_or(0)
        };
        let visible_rows = area.bottom().saturating_sub(y);
        let height = if compact { 1 } else { 2 };
        let top = active as u16 * stride;
        if top < self.rail_scroll {
            self.rail_scroll = top;
        }
        if top + height > self.rail_scroll + visible_rows {
            self.rail_scroll = top + height - visible_rows.min(top + height);
        }
        let scroll = self.rail_scroll;
        let tabs = self.tabs.clone();
        // Every tab of the rail is mounted (the compact rail has no pulses).
        if compact {
            self.rail_fx.clear();
            self.rail_shimmer.clear();
        } else {
            self.rail_fx.retain(|id, _| tabs.contains(id));
            self.rail_shimmer.retain(|id, _| tabs.contains(id));
        }
        // Pulses stay inside the scrollbox (from the first tab row down).
        let clip = (y, area.bottom());
        for (i, id) in tabs.iter().enumerate() {
            let ty = (i as u16 * stride).checked_sub(scroll).map(|o| y + o);
            let Some(ty) = ty else { continue };
            if ty + height > area.bottom() {
                break;
            }
            let selected = current_root.as_deref() == Some(id.as_str());
            let rowbg = if selected { selected_bg } else { bg };
            let rect = Rect::new(area.x, ty, w, height);
            if rowbg.a > 0 {
                fill(buf, rect, rowbg.tui());
            }
            let effective_bg = if rowbg.a > 0 { rowbg } else { bg };
            let (label, num_c) = self.tab_indicator(t, Some(id), i, effective_bg, selected);
            if compact {
                let label = if label.is_empty() {
                    locale::graphemes(&self.tab_title(id))
                        .first()
                        .map(|g| g.to_string())
                        .unwrap_or_else(|| "U".into())
                } else {
                    label
                };
                let x = area.x + (w.saturating_sub(sw(&label) as u16)) / 2;
                put(
                    buf,
                    x,
                    ty,
                    &label,
                    fg(if selected { t.text.base } else { num_c }).bg(effective_bg.tui()),
                    sw(&label),
                );
                if selected {
                    put(
                        buf,
                        area.x,
                        ty.saturating_sub(1),
                        &"▄".repeat(w as usize),
                        Style::default().fg(selected_bg.tui_or_reset()).bg(bg.tui()),
                        w as usize,
                    );
                    if ty + 1 < area.bottom() {
                        put(
                            buf,
                            area.x,
                            ty + 1,
                            &"▀".repeat(w as usize),
                            Style::default().fg(selected_bg.tui_or_reset()).bg(bg.tui()),
                            w as usize,
                        );
                    }
                }
            } else {
                // The pulses paint under the tab's text (`zIndex` 0), over its background.
                let prev = i.checked_sub(1).map(|p| tabs[p].clone());
                let look = self.rail_tab_fx(
                    buf,
                    t,
                    area.x,
                    ty,
                    w,
                    id,
                    prev.as_deref(),
                    i + 1 == n,
                    selected,
                    rowbg,
                    delta,
                    clip,
                );
                let num_c = if self.shows_unread_color(id, selected) {
                    num_c
                } else {
                    look.number
                };
                // `TabIndicator` (`numberWidth + 1` wide: the label right-aligned before a 1-cell padding), then the title
                // up to 1 cell before the edge; the detail row starts at the same column (`prefixWidth`).
                let ind = format!("{label:>num_w$} ");
                put(buf, area.x, ty, &ind, fg(num_c), ind.chars().count());
                let tx = area.x + (num_w + 1) as u16;
                let tw = (w as usize).saturating_sub(num_w + 1 + 1);
                // `foreground()`: the selected tab's title in `text.base`, the others muted.
                let title_fg = if selected { t.text.base } else { t.text.muted };
                let mut st = fg(title_fg);
                if selected {
                    st = st.add_modifier(Modifier::BOLD);
                }
                if self.title_generating.contains(id.as_str()) && !self.config.animations() {
                    st = fg(title_fg).add_modifier(Modifier::DIM);
                }
                let shown = title_fade(&self.tab_title(id), tw);
                let (level, glow) = look.title_glow;
                if level > 0.0 {
                    let mut cx = tx;
                    for (k, gph) in locale::graphemes(&shown).into_iter().enumerate() {
                        let c = crate::app::tab_fx::glow_text_color(
                            title_fg,
                            glow,
                            1 + num_w + k,
                            w as usize,
                            level,
                        );
                        cx += put(
                            buf,
                            cx,
                            ty,
                            gph,
                            st.fg(c.tui()),
                            (tx as usize + tw).saturating_sub(cx as usize),
                        ) as u16;
                    }
                } else {
                    put(buf, tx, ty, &shown, st, tw);
                }
                let backdrop = tint(t.background.raised.base, rowbg, rowbg.a as f64 / 255.0);
                self.tab_title_shimmer(buf, true, id, tx, ty, tw, backdrop, delta);
                let detail = self.tab_detail(id);
                let dw = (w as usize).saturating_sub(num_w + 1 + 2);
                put(
                    buf,
                    tx,
                    ty + 1,
                    &locale::take_width(&detail, dw),
                    fg(tint(t.text.muted, effective_bg, 0.35)),
                    dw,
                );
            }
            self.tab_hits.push((rect, Some(id.clone())));
        }
        // Add slot.
        let ay = (n as u16 * stride).checked_sub(scroll).map(|o| y + o);
        if let Some(ay) = ay
            && ay < area.bottom()
        {
            let rect = Rect::new(area.x, ay, w, 1);
            if new_tab && selected_bg.a > 0 {
                fill(buf, rect, selected_bg.tui());
            }
            let rbg = if new_tab && selected_bg.a > 0 {
                selected_bg
            } else {
                bg
            };
            let plus_c = if new_tab {
                t.text.base
            } else {
                tint(t.text.formfield.base, rbg, 0.55)
            };
            if compact {
                put(
                    buf,
                    area.x + (w.saturating_sub(1)) / 2,
                    ay,
                    "+",
                    fg(plus_c).bg(rbg.tui()),
                    1,
                );
            } else {
                put(buf, area.x + 1, ay, "+ ", fg(plus_c).bg(rbg.tui()), 2);
                let mut st = fg(if new_tab { t.text.base } else { t.text.muted }).bg(rbg.tui());
                if new_tab {
                    st = st.add_modifier(Modifier::BOLD);
                }
                put(
                    buf,
                    area.x + 3,
                    ay,
                    NEW_SESSION_TAB_TITLE,
                    st,
                    (w as usize).saturating_sub(4),
                );
            }
            self.tab_hits.push((rect, None));
        }
        // Resize handle highlight while resizing.
        if self.resizing == Some(Resizing::Rail) {
            for yy in area.top()..area.bottom() {
                buf[(area.right() - 1, yy)].set_bg(t.background.raised.high.tui());
            }
        }
    }
}

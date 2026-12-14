//! Horizontal tab strip drawing.

use super::{NEW_SESSION_TAB_TITLE, tab_layout, title_fade};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::*;
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

impl App {
    pub(super) fn draw_strip(&mut self, buf: &mut Buffer, area: Rect, t: &Theme, delta: f64) {
        let current_root = self.session_id().map(|s| self.store.root(s));
        let mut items: Vec<(Option<String>, String)> = self
            .tabs
            .iter()
            .map(|id| (Some(id.clone()), self.tab_title(id)))
            .collect();
        let new_tab = current_root.is_none();
        if new_tab {
            items.push((None, "+".into()));
        }
        let n = items.len();
        let active = items
            .iter()
            .position(|(id, _)| *id == current_root)
            .unwrap_or(n - 1);
        let show_plus = !new_tab;
        let avail = (area.width as usize).saturating_sub(if show_plus { 3 } else { 0 });
        let (start, widths) = tab_layout(n, active, avail);
        let num_w = 2.max(n.to_string().len());
        // Only the visible tabs are mounted.
        let shown: Vec<String> = items[start..start + widths.len()]
            .iter()
            .filter_map(|(id, _)| id.clone())
            .collect();
        self.strip_fx.retain(|id, _| shown.contains(id));
        self.strip_shimmer.retain(|id, _| shown.contains(id));
        let mut x = area.x;
        if start > 0 {
            let m = format!("‹{start} ");
            put(buf, x, area.y, &m, fg(t.text.muted), sw(&m));
            x += sw(&m) as u16;
        }
        for (k, wdt) in widths.iter().enumerate() {
            let i = start + k;
            let (id, title) = &items[i];
            let selected = i == active;
            let bgc = if selected {
                t.dec(t.background.raised.base)
            } else {
                t.background.base
            };
            let fgc = if selected { t.text.base } else { t.text.muted };
            let rect = Rect::new(x, area.y, *wdt as u16, 1);
            fill(buf, rect, bgc.tui());
            let (label, mut num_c) = self.tab_indicator(t, id.as_deref(), i, bgc, selected);
            let mut glow = None;
            if let Some(id) = id.as_deref() {
                // The pulse paints under the tab's text (`zIndex` 0); the number brightens with its sweep.
                let look =
                    self.strip_tab_fx(buf, t, x, area.y, *wdt as u16, id, selected, bgc, delta);
                if !self.shows_unread_color(id, selected) {
                    num_c = look.number;
                }
                glow = self.strip_glow_color(t, id, selected, bgc);
            }
            let ind = format!("{label:>num_w$} ");
            put(buf, x, area.y, &ind, fg(num_c), *wdt);
            let tw = wdt.saturating_sub(1 + num_w);
            let mut st = fg(fgc);
            if selected {
                st = st.add_modifier(Modifier::BOLD);
            }
            // A title being generated is dimmed instead of shimmering when animations are off.
            if id
                .as_deref()
                .is_some_and(|i| self.title_generating.contains(i))
                && !self.config.animations()
            {
                st = fg(fgc).add_modifier(Modifier::DIM);
            }
            let title = if id.is_none() {
                NEW_SESSION_TAB_TITLE.to_string()
            } else {
                title.clone()
            };
            let shown = title_fade(&title, tw);
            match glow {
                // Title characters over the glow tinge toward it (`glowTextColor`).
                Some(g) => {
                    let mut cx = x + (num_w + 1) as u16;
                    for (k, gph) in locale::graphemes(&shown).into_iter().enumerate() {
                        let c =
                            crate::app::tab_fx::glow_text_color(fgc, g, 1 + num_w + k, *wdt, 1.0);
                        cx += put(
                            buf,
                            cx,
                            area.y,
                            gph,
                            st.fg(c.tui()),
                            (x + *wdt as u16).saturating_sub(cx) as usize,
                        ) as u16;
                    }
                }
                None => {
                    put(buf, x + (num_w + 1) as u16, area.y, &shown, st, tw);
                }
            }
            if let Some(id) = id.as_deref() {
                self.tab_title_shimmer(
                    buf,
                    false,
                    id,
                    x + (num_w + 1) as u16,
                    area.y,
                    tw,
                    bgc,
                    delta,
                );
            }
            self.tab_hits.push((rect, id.clone()));
            x += *wdt as u16;
        }
        let shown_end = start + widths.len();
        if shown_end < n {
            let m = format!(" {}›", n - shown_end);
            put(buf, x, area.y, &m, fg(t.text.muted), sw(&m));
            x += sw(&m) as u16;
        }
        if show_plus {
            put(buf, x, area.y, " + ", fg(t.text.muted), 3);
            self.tab_hits.push((Rect::new(x, area.y, 3, 1), None));
        }
    }

    /// `TabIndicator`'s color: an unread, idle tab that is not selected shows the unread color; otherwise the
    /// number color (`props.color`).
    pub(super) fn shows_unread_color(&self, id: &str, selected: bool) -> bool {
        let st = self.tab_status(id);
        !selected && st.unread.is_some() && !st.busy && st.attention.is_none()
    }
}

//! Session tabs: horizontal strip, vertical rail (normal + compact), tab context menu and rail
//! resizing (`src/component/session-tabs.tsx`, `src/context/session-tabs-model.ts`).

mod menu;
mod mouse;
mod rail;
mod strip;

use super::{App, Route};
use crate::theme::{Rgba, Theme, tint};
use crate::ui::text::*;
use crate::util::locale;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

pub const SESSION_SIDEBAR_WIDTH: u16 = 42;
pub const SESSION_SIDEBAR_MIN_WIDTH: u16 = 36;
pub const SESSION_TABS_COMPACT_WIDTH: u16 = 5;
pub const SESSION_SIDEBAR_MAX_WIDTH: u16 = 72;
pub const SESSION_CONTENT_MIN_WIDTH: u16 = 44;
pub const SESSION_TABS_COMPACT_BREAKPOINT: u16 = 12;
pub const NEW_SESSION_TAB_TITLE: &str = "New session";

#[derive(Clone, Debug, PartialEq)]
pub struct TabMenu {
    pub x: u16,
    pub y: u16,
    pub session: Option<String>,
    pub selected: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resizing {
    Rail,
    Pane,
    Sidebar,
}

#[derive(Clone, Debug, Default)]
pub struct TabStatus {
    pub attention: Option<&'static str>,
    pub busy: bool,
    pub unread: Option<&'static str>,
}

/// `sessionTabDetail(project, current, default, worktree)`.
pub fn session_tab_detail(
    project: &str,
    current: Option<&str>,
    default: Option<&str>,
    worktree: bool,
) -> String {
    let branch = if worktree && current != default {
        current
    } else {
        None
    };
    match branch {
        Some(b) if !project.is_empty() => format!("{project} ⎇ {b}"),
        Some(b) => b.to_string(),
        None => project.to_string(),
    }
}

/// `clamp_sidebar_width` (frame/layout.rs): at least 36, at most 72, always
/// leaving 64 columns for the session pane.
pub fn clamp_sidebar_width(w: u16, room: u16) -> u16 {
    SESSION_SIDEBAR_MIN_WIDTH.max(
        w.min(SESSION_SIDEBAR_MAX_WIDTH)
            .min(room.saturating_sub(64)),
    )
}

/// `clampVerticalTabsWidth`: `max(5, min(w, 72, termW - 44))`.
pub fn clamp_rail(w: u16, term_w: u16) -> u16 {
    SESSION_TABS_COMPACT_WIDTH.max(
        w.min(SESSION_SIDEBAR_MAX_WIDTH)
            .min(term_w.saturating_sub(SESSION_CONTENT_MIN_WIDTH)),
    )
}

/// `adaptiveSessionTabLayout`: (start index, widths of visible tabs).
pub fn tab_layout(n: usize, active: usize, avail: usize) -> (usize, Vec<usize>) {
    const TAB: usize = 22;
    const MAX: usize = 32;
    const MIN: usize = 8;
    if n == 0 {
        return (0, vec![]);
    }
    let mut visible = if avail >= TAB {
        1 + (avail - TAB) / MIN
    } else {
        1
    }
    .clamp(1, n);
    let mut start = 0;
    let mut content = avail;
    for _ in 0..3 {
        start = (active + 1).saturating_sub(visible);
        start = start.min(n - visible);
        let before = start;
        let after = n - start - visible;
        let markers = if before > 0 {
            before.to_string().len() + 2
        } else {
            0
        } + if after > 0 {
            after.to_string().len() + 2
        } else {
            0
        };
        content = avail.saturating_sub(markers);
        let next = if content >= TAB {
            1 + (content - TAB) / MIN
        } else {
            1
        }
        .clamp(1, n);
        if next == visible {
            break;
        }
        visible = next;
    }
    let mut widths = vec![0; visible];
    if content >= TAB * visible {
        let total = content.min(MAX * visible);
        let each = total / visible;
        let rem = total % visible;
        for (i, w) in widths.iter_mut().enumerate() {
            *w = each + usize::from(i < rem);
        }
    } else if visible == 1 {
        widths[0] = content;
    } else {
        let total = content;
        let inactive = ((total - TAB.min(total)) / (visible - 1)).clamp(MIN, TAB);
        for (i, w) in widths.iter_mut().enumerate() {
            *w = inactive;
            if start + i == active {
                *w = total.saturating_sub(inactive * (visible - 1));
            }
        }
    }
    (start, widths)
}

impl App {
    pub fn rail_width(&self) -> u16 {
        clamp_rail(self.rail_pref, self.size.0)
    }

    /// Whether the vertical rail is shown (`tabs.layout == vertical` and it fits).
    pub fn vertical_tabs(&self) -> bool {
        !self.tabs_hidden && self.vertical_tabs_fit() && self.tabs_available()
    }

    /// Hides or shows the vertical tabs, by key, command or edge click. The
    /// first hide says how to bring them back (`set_rail_hidden`).
    pub fn toggle_tabs(&mut self) {
        self.tabs_hidden = !self.tabs_hidden;
        let hide = self.tabs_hidden;
        self.keyed.update("layout", move |v| {
            if !v.is_object() {
                *v = serde_json::json!({});
            }
            v["tabsHidden"] = serde_json::json!(hide);
        });
        if hide && !self.tabs_hinted {
            self.tabs_hinted = true;
            self.keyed.update("layout", |v| {
                if !v.is_object() {
                    *v = serde_json::json!({});
                }
                v["tabsHiddenHinted"] = serde_json::json!(true);
            });
            let key = self.keybinds.shortcut("session.tabs.toggle");
            let message = if key.is_empty() {
                "Tabs hidden".to_string()
            } else {
                format!("Tabs hidden · {key}")
            };
            let mut toast = crate::app::Toast::new("info", message);
            toast.action = Some(("Show tabs".into(), "session.tabs.toggle".into()));
            self.toast(toast);
        }
        self.dirty = true;
    }

    /// `tabs.layout == vertical` and the rail fits beside the session's preferred width.
    pub fn vertical_tabs_fit(&self) -> bool {
        self.config.tabs_layout() == "vertical" && self.size.0 >= self.rail_width() + 64
    }

    /// Tabs are shown (`tabsVisible`): available, and no full-screen panel covers them.
    pub fn tabs_available(&self) -> bool {
        self.tabs_available_base() && !self.panel_fullscreen()
    }

    /// `tabsAvailable`: tabs enabled with at least one tab, outside plugin routes and after startup resolves.
    pub fn tabs_available_base(&self) -> bool {
        !self.resolving
            && self.config.tabs_enabled()
            && !self.tabs.is_empty()
            && !matches!(self.route, Route::Plugin(_))
    }

    pub fn tab_status(&self, root: &str) -> TabStatus {
        let mut fam = self.store.family_of(root);
        if !fam.iter().any(|f| f == root) {
            fam.push(root.to_string());
        }
        let attention = if fam.iter().any(|id| {
            self.store
                .permissions
                .get(id)
                .is_some_and(|p| !p.is_empty())
        }) {
            Some("permission")
        } else if fam
            .iter()
            .any(|id| self.store.forms.get(id).is_some_and(|p| !p.is_empty()))
        {
            Some("question")
        } else {
            None
        };
        // Parked synthetic context (user shells, plan reminders) stays pending without execution; only work counts as busy.
        let busy = fam.iter().any(|id| {
            self.store.is_running(id)
                || self
                    .store
                    .pending
                    .get(id)
                    .is_some_and(|p| p.iter().any(|i| i.kind != "synthetic"))
        });
        let current = self.session_id().map(|s| self.store.root(s));
        let unread = self.store.session(root).and_then(|s| {
            let idle = s.time.idle?;
            if current.as_deref() == Some(root) || idle <= s.time.viewed.unwrap_or(0) {
                return None;
            }
            Some(if s.outcome.as_deref() == Some("failed") {
                "error"
            } else {
                "activity"
            })
        });
        TabStatus {
            attention,
            busy,
            unread,
        }
    }

    /// Indicator label + color for a tab (`TabIndicator`).
    fn tab_indicator(
        &self,
        t: &Theme,
        id: Option<&str>,
        index: usize,
        bg: Rgba,
        selected: bool,
    ) -> (String, Rgba) {
        let numbers = self.config.tabs_indicators() == "numbers";
        let st = id.map(|i| self.tab_status(i)).unwrap_or_default();
        let unread_color = t.accent(200);
        let idle = tint(t.text.formfield.base, bg, 0.55);
        let feedback = if st.attention.is_some() {
            Some(t.accent(200))
        } else if st.unread == Some("error") {
            Some(t.text.feedback.error.base)
        } else {
            None
        };
        let color = if st.busy && st.attention.is_none() {
            t.interactive(200)
        } else if let Some(f) = feedback {
            f
        } else if st.unread.is_some() {
            unread_color
        } else {
            idle
        };
        let _ = selected;
        let label = if numbers {
            (index + 1).to_string()
        } else if st.attention == Some("permission") {
            "!".into()
        } else if st.attention == Some("question") {
            "?".into()
        } else if st.busy {
            if self.config.animations() {
                SPINNER_GLYPH.to_string()
            } else {
                "⠋".into()
            }
        } else if id.is_none() {
            "+".into()
        } else if st.unread.is_some() {
            "•".into()
        } else {
            String::new()
        };
        (label, color)
    }

    fn tab_title(&self, id: &str) -> String {
        self.store
            .session(id)
            .and_then(|s| s.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| NEW_SESSION_TAB_TITLE.into())
    }

    fn tab_detail(&self, id: &str) -> String {
        let Some(s) = self.store.session(id) else {
            return String::new();
        };
        let dir = s.location.directory.clone();
        let loc = self.store.locations.get(&dir);
        let project = loc
            .and_then(|l| l.info.as_ref())
            .map(|i| locale::basename(&i.project.canonical).to_string())
            .unwrap_or_else(|| locale::basename(&dir).to_string());
        let vcs = loc.and_then(|l| l.vcs.as_ref());
        let current = vcs
            .and_then(|v| v.pointer("/branch/current"))
            .and_then(|b| b.as_str());
        let default = vcs
            .and_then(|v| v.pointer("/branch/default"))
            .and_then(|b| b.as_str());
        let worktree = loc
            .and_then(|l| l.info.as_ref())
            .is_some_and(|i| i.project.directory != i.project.canonical);
        session_tab_detail(&project, current, default, worktree)
    }

    /// Draw tabs (strip or rail) and return the remaining content area.
    pub fn draw_tabs_frame(&mut self, buf: &mut Buffer, area: Rect, t: &Theme) -> Rect {
        self.tab_hits.clear();
        let delta = self.fx_step();
        if !self.tabs_available() {
            self.rail_fx.clear();
            self.strip_fx.clear();
            self.rail_shimmer.clear();
            self.strip_shimmer.clear();
            return area;
        }
        if self.vertical_tabs() {
            self.strip_fx.clear();
            self.strip_shimmer.clear();
            let w = self.rail_width();
            self.draw_rail(buf, Rect::new(area.x, area.y, w, area.height), t, delta);
            return Rect::new(area.x + w, area.y, area.width - w, area.height);
        }
        self.rail_fx.clear();
        self.rail_shimmer.clear();
        if area.height <= 4 {
            self.strip_fx.clear();
            self.strip_shimmer.clear();
            return area;
        }
        self.draw_strip(buf, Rect::new(area.x, area.y, area.width, 1), t, delta);
        Rect::new(area.x, area.y + 1, area.width, area.height - 1)
    }
}

/// Title fade: when a title overflows, the last 4 cells are cut with an ellipsis-free fade
/// (approximated by a hard cut).
fn title_fade(title: &str, w: usize) -> String {
    locale::take_width(title, w)
}

#[cfg(test)]
mod tests;

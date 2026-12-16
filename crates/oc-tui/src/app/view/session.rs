//! The session view: layout, transcript lines, and the transcript pane.

use super::{SLINE_BLANK, pad, s};
use crate::api::types::{Content, Message};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{
    Click, SLine, SPINNER_FRAMES, Seg, clip, dim, draw_line_iter, draw_lines, fg, put,
};
use crate::ui::transcript;
use crate::util::locale::width as sw;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use std::collections::HashSet;

/// How open a slide-in panel is at `now` (upstream frame/slide.rs): 96 ms in
/// 4 steps, easing out cubic; 1 when animations are off or no slide runs.
fn slide_openness(since: Option<std::time::Instant>, animations: bool) -> f64 {
    const DURATION: f64 = 96.0;
    const STEPS: f64 = 4.0;
    if !animations {
        return 1.0;
    }
    let Some(since) = since else { return 1.0 };
    let elapsed = since.elapsed().as_secs_f64() * 1000.0;
    if elapsed >= DURATION {
        return 1.0;
    }
    let step = (elapsed / DURATION * STEPS).ceil() / STEPS;
    1.0 - (1.0 - step).powi(3)
}

impl App {
    pub(super) fn draw_session(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
        sid: &str,
        cursor: &mut Option<(u16, u16)>,
    ) {
        self.follow_sidebar_setting();
        let rail = if self.vertical_tabs() {
            self.rail_width()
        } else {
            0
        };
        let wide = area.width.saturating_sub(rail) > self.sidebar_width() + 78;
        let sidebar = self.sidebar_visible();
        let mut pane = area;
        let explicit_sidebar = self.views.get(sid).and_then(|v| v.sidebar_open) == Some(true);
        if self.active_panel().is_some() {
            if self.panel_fullscreen() {
                // The session pane is hidden; the panel takes the frame and the keyboard.
                self.right_focus = true;
                self.terminal_rect = area;
                let l = super::super::diffview::DiffLayout {
                    width: area.width,
                    docked: false,
                    focused: true,
                    panel: true,
                };
                self.draw_diff_in(buf, area, t, l);
                return;
            }
            let size = self.pane_width(area.width);
            pane = Rect::new(area.x, area.y, area.width - size, area.height);
            let right = Rect::new(area.right() - size, area.y, size, area.height);
            self.terminal_rect = right;
            let l = super::super::diffview::DiffLayout {
                width: size,
                docked: true,
                focused: self.right_focus,
                panel: true,
            };
            self.draw_diff_in(buf, right, t, l);
            if self.resizing == Some(super::super::tabs::Resizing::Pane) && area.width >= 3 {
                let hx = right.x.saturating_sub(1);
                for y in right.top()..right.bottom() {
                    buf[(hx, y)].set_bg(t.background.raised.high.tui());
                }
            }
        } else if let Some(pty) = self.terminal_visible().filter(|_| !explicit_sidebar) {
            let size = self.pane_width(area.width);
            pane = Rect::new(area.x, area.y, area.width - size, area.height);
            let right = Rect::new(area.right() - size, area.y, size, area.height);
            self.terminal_rect = right;
            let c = self.draw_terminal(buf, right, t, &pty);
            if self.right_focus {
                *cursor = c;
            }
            if self.resizing == Some(super::super::tabs::Resizing::Pane) && area.width >= 3 {
                let hx = right.x.saturating_sub(1);
                for y in right.top()..right.bottom() {
                    buf[(hx, y)].set_bg(t.background.raised.high.tui());
                }
            }
        } else if sidebar && wide {
            let sw = self.sidebar_width().min(area.width);
            pane = Rect::new(area.x, area.y, area.width - sw, area.height);
            let rect = Rect::new(area.right() - sw, area.y, sw, area.height);
            self.sidebar_rect = Some(rect);
            self.draw_sidebar(buf, rect, t, sid);
            if self.resizing == Some(super::super::tabs::Resizing::Sidebar) {
                for y in rect.top()..rect.bottom() {
                    buf[(rect.x, y)].set_bg(t.background.raised.high.tui());
                }
            }
        }
        let padx = if area.width < 44 { 1 } else { 2 };
        let inner = Rect::new(
            pane.x + padx,
            pane.y,
            pane.width.saturating_sub(padx * 2),
            pane.height.saturating_sub(1),
        );
        let width = inner.width as usize;
        // Bottom dock.
        let mut dock: Vec<SLine> = Vec::new();
        let queued = self.queued_prompts();
        let permission = self.active_permission();
        let form = self.active_form();
        if !queued.is_empty() && permission.is_none() && form.is_none() {
            let bg = t.background.raised.base.tui();
            let first = queued[0]
                .payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .replace('\n', " ");
            let bar = Seg::new("┃", Style::default().fg(t.border.tui()).bg(bg));
            let text = vec![
                s(format!("{} queued", queued.len()), t.text.base),
                s(format!(" · {first}"), t.text.muted),
            ];
            dock.push(
                SLine::new(vec![bar.clone()])
                    .with_bg(Some(bg))
                    .on_click(Some(Click::QueuedDialog)),
            );
            let mut l = vec![bar.clone(), pad(2)];
            // `paddingLeft` 2, `paddingRight` 2 (2.2.7; was 1).
            l.extend(clip(&text, width.saturating_sub(5)));
            dock.push(
                SLine::new(l)
                    .with_bg(Some(bg))
                    .on_click(Some(Click::QueuedDialog)),
            );
            dock.push(
                SLine::new(vec![bar])
                    .with_bg(Some(bg))
                    .on_click(Some(Click::QueuedDialog)),
            );
            dock.push(SLine::blank());
        }
        let mut prompt_lines = None;
        // `<Match when={composerVisible()}>` first: an open composer hides a form (as upstream), and a permission
        // prompt hides the composer (`composer_open`, 2.3.1).
        if self.composer_open() {
            dock.extend(self.composer_lines(t, width));
        } else if let Some(p) = &permission {
            dock.extend(self.permission_lines(t, width, p));
        } else if form.is_some() {
            dock.extend(self.form_lines(t, width));
        } else if let Some(dir) = self.location_missing() {
            dock.extend(self.location_missing_lines(t, width, &dir));
        } else {
            prompt_lines = Some(self.prompt_lines(t, width));
        }
        let prompt_h = prompt_lines.as_ref().map(|p| p.0.len()).unwrap_or(0);
        let max_dock = (inner.height as usize).saturating_sub(4);
        let dock_h = (dock.len() + prompt_h).min(max_dock) as u16;
        // Status strip: the busy rows (opencode-rs addition) between blank rows, so they never touch the transcript or the
        // prompt box, or (idle) one row for "Jump to latest".
        let away = self
            .views
            .get(sid)
            .is_some_and(|v| v.scroll_from_bottom > 0);
        let jump = "Jump to latest ↓";
        let busy_w = if away {
            width.saturating_sub(sw(jump) + 1)
        } else {
            width
        };
        let busy = self.busy_lines(t, busy_w, self.highlight(t));
        let strip_h = if busy.is_empty() {
            1
        } else {
            busy.len() as u16 + 2
        };
        let strip_y = inner.bottom().saturating_sub(dock_h + strip_h).max(inner.y);
        let transcript = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            strip_y.saturating_sub(inner.y),
        );
        self.draw_transcript(buf, transcript, t, sid, width);
        if away {
            let x = inner.right().saturating_sub(sw(jump) as u16);
            put(
                buf,
                x,
                strip_y,
                jump,
                fg(t.text.action.secondary.base),
                sw(jump),
            );
            self.hits
                .push((Rect::new(x, strip_y, sw(jump) as u16, 1), Click::JumpBottom));
        }
        if !busy.is_empty() {
            let y = strip_y + 1;
            let h = (busy.len() as u16).min(inner.bottom().saturating_sub(y));
            draw_lines(buf, Rect::new(inner.x, y, busy_w as u16, h), &busy, 0, "");
        }
        // Dock.
        let mut y = strip_y + strip_h;
        let dock_rect = Rect::new(inner.x, y, inner.width, (dock.len() as u16).min(dock_h));
        let hits = draw_lines(buf, dock_rect, &dock, 0, "");
        self.hits.extend(hits);
        y += dock_rect.height;
        if let Some(pl) = prompt_lines {
            let h = (pl.0.len() as u16).min(inner.bottom().saturating_sub(y));
            self.render_prompt(buf, Rect::new(inner.x, y, inner.width, h), t, pl, cursor);
        }
        // Narrow sidebar overlay (also a floated sidebar at any width).
        let floating = self.views.get(sid).is_some_and(|v| v.sidebar_float)
            && self.active_panel().is_none()
            && self.terminal_visible().is_none();
        if sidebar
            && ((floating && !self.panel_fullscreen())
                || (!wide && self.views.get(sid).and_then(|v| v.sidebar_open) == Some(true)))
        {
            dim(buf, area, 70, t.background.base);
            let full = self.sidebar_width().min(area.width);
            let openness = if floating {
                let since = self.views.get(sid).and_then(|v| v.sidebar_float_since);
                slide_openness(since, self.config.animations())
            } else {
                1.0
            };
            let sw = ((full as f64 * openness).round() as u16).max(1).min(full);
            let rect = Rect::new(area.right() - sw, area.y, sw, area.height);
            self.sidebar_rect = Some(rect);
            self.draw_sidebar(buf, rect, t, sid);
        } else if !wide {
            self.sidebar_rect = None;
        }
    }

    /// Render the whole transcript from scratch (the reference for the incremental
    /// [`super::super::tcache::TranscriptCache`], which must produce exactly these lines and marks).
    pub fn render_transcript_lines(
        &self,
        sid: &str,
        width: usize,
    ) -> (Vec<SLine>, Vec<(usize, String, bool)>) {
        let t = self.theme();
        let messages = self.store.messages(sid).to_vec();
        let pending = self.store.pending.get(sid).cloned().unwrap_or_default();
        let queued: HashSet<String> = pending
            .iter()
            .filter(|i| i.kind == "user" && i.delivery == "queue")
            .map(|i| i.id.clone())
            .collect();
        let boundary = self
            .store
            .session(sid)
            .and_then(|s| s.revert.as_ref().map(|r| r.message_id.clone()));
        let visible: Vec<Message> = messages
            .iter()
            .filter(|m| !queued.contains(&m.id))
            .filter(|m| boundary.as_ref().is_none_or(|b| m.id < *b))
            .cloned()
            .collect();
        let inputs: HashSet<String> = pending
            .iter()
            .filter(|i| i.kind != "compaction")
            .map(|i| i.id.clone())
            .collect();
        let compactions: Vec<String> = pending
            .iter()
            .filter(|i| i.kind == "compaction")
            .map(|i| i.id.clone())
            .collect();
        let blocked: HashSet<String> = self
            .store
            .permissions
            .get(sid)
            .map(|l| {
                l.iter()
                    .filter_map(|p| p.tool_id().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let rows = transcript::build_rows(
            &visible,
            &inputs,
            &compactions,
            self.config.turn_tokens().is_some(),
            self.config.verbosity(),
            &blocked,
        );
        let env = self.transcript_env(sid);
        let label = |id: &str| self.session_link_label(id);
        let links = crate::ui::markdown::SessionLinks::new(&label);
        let mut ctx = self.transcript_ctx(&env, &visible, width, None, None);
        ctx.links = Some(&links);
        let light = self.themes.effective_mode() == crate::theme::Mode::Light;
        let mut out = Vec::new();
        let mut marks: Vec<(usize, String, bool)> = Vec::new();
        let has_text = |m: &Message| {
            m.content
                .iter()
                .any(|c| matches!(c, Content::Text { text, .. } if !text.trim().is_empty()))
        };
        for row in &rows {
            let lines = transcript::render_row(&ctx, row, light);
            if lines.is_empty() {
                continue;
            }
            let mid = match row {
                transcript::Row::Entry(transcript::Entry::Message(id)) => visible
                    .iter()
                    .find(|m| &m.id == id)
                    .filter(|m| m.kind == "user" && !m.text_str().trim().is_empty())
                    .map(|m| (m.id.clone(), true)),
                transcript::Row::Entry(transcript::Entry::Part(r)) => {
                    Some(r.message.clone()).map(|m| (m, false))
                }
                transcript::Row::Entry(transcript::Entry::Footer(id)) => Some((id.clone(), false)),
                transcript::Row::Group { children, .. } => {
                    let mut refs = Vec::new();
                    fn first(nodes: &[transcript::Node], out: &mut Vec<String>) {
                        for n in nodes {
                            match n {
                                transcript::Node::Entry(transcript::Entry::Part(r)) => {
                                    out.push(r.message.clone())
                                }
                                transcript::Node::Group { children, .. } => first(children, out),
                                _ => {}
                            }
                        }
                    }
                    first(children, &mut refs);
                    refs.into_iter().next().map(|m| (m, false))
                }
                _ => None,
            };
            if let Some((id, user)) = mid
                && (user
                    || visible
                        .iter()
                        .any(|m| m.id == id && m.kind == "assistant" && has_text(m)))
                && !marks.iter().any(|(_, x, _)| *x == id)
            {
                marks.push((if user { out.len() + 1 } else { out.len() }, id, user));
            }
            out.push(SLine::blank());
            out.extend(lines);
        }
        // Background tool hint.
        if let Some(m) = visible
            .iter()
            .rev()
            .find(|m| m.kind == "assistant" && m.time.completed.is_none())
        {
            let long = m.content.iter().any(|c| {
                matches!(c, Content::Tool(tp) if tp.state.status == "running"
                && transcript::canonical_tool(&tp.name) == "shell"
                && tp.time.ran.is_some_and(|r| self.now() - r >= 3000))
            });
            if long {
                out.push(SLine::blank());
                out.push(SLine::new(vec![
                    pad(3),
                    s("Press ", t.text.muted),
                    s(self.keybinds.shortcut("session.background"), t.text.base),
                    s(" to move running work to the background", t.text.muted),
                ]));
            }
        }
        if let Some(b) = boundary {
            let count = messages
                .iter()
                .filter(|m| m.kind == "user" && m.id >= b)
                .count();
            let files = self
                .store
                .session(sid)
                .and_then(|s| s.revert.as_ref().and_then(|r| r.files.clone()))
                .unwrap_or_default();
            out.push(SLine::blank());
            out.extend(transcript::revert_banner(&ctx, count, &files));
        }
        (out, marks)
    }

    fn draw_transcript(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        _t: &Theme,
        sid: &str,
        width: usize,
    ) {
        self.transcript_rect = area;
        if area.height == 0 {
            return;
        }
        // Only rows whose inputs changed are rendered again, and only as far up as the window
        // reaches (the rest completes over the next frames); the window is drawn by reference.
        let slack = self.views.get(sid).map(|v| v.nav_slack).unwrap_or(0);
        let h = area.height as usize;
        let from_bottom = self
            .views
            .get(sid)
            .map(|v| v.scroll_from_bottom)
            .unwrap_or(0);
        self.transcript_sync_need(sid, width, Some((from_bottom + h).saturating_sub(slack)));
        if !self.tcache.is_complete() {
            // The rows above the window are still being rendered: the total is not known yet, so
            // the window is addressed from the bottom (it lies entirely in the rendered part).
            self.transcript_lines = usize::MAX / 2;
            let lines = self.tcache.window_bottom(from_bottom, h, slack);
            let rows: Vec<(usize, crate::ui::images::ImageRow)> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| l.image.clone().map(|r| (i, r)))
                .collect();
            let hits = draw_line_iter(buf, area, lines.into_iter(), SPINNER_FRAMES[0]);
            self.hits.extend(hits);
            self.draw_strip_rows(buf, area, &rows, area);
            return;
        }
        let total = self.tcache.len() + slack;
        self.transcript_lines = total;
        let max = total.saturating_sub(h);
        let from_bottom = from_bottom.min(max);
        if let Some(v) = self.views.get_mut(sid) {
            v.scroll_from_bottom = from_bottom;
        }
        let offset = max - from_bottom;
        let visible = total.saturating_sub(offset).min(h);
        let rows: Vec<(usize, crate::ui::images::ImageRow)> = self
            .tcache
            .iter_from(offset)
            .take(visible)
            .enumerate()
            .filter_map(|(i, l)| l.image.clone().map(|r| (i, r)))
            .collect();
        let lines = self
            .tcache
            .iter_from(offset)
            .chain(std::iter::repeat(&SLINE_BLANK))
            .take(visible);
        let hits = draw_line_iter(buf, area, lines, SPINNER_FRAMES[0]);
        self.hits.extend(hits);
        self.draw_strip_rows(buf, area, &rows, area);
    }
}

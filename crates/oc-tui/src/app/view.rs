//! Screen rendering: root layout, home, session view, prompt box, sidebar, tabs, toasts,
//! permission/form prompts, autocomplete popup and overlays.

use super::{App, Route};
use crate::theme::{Rgba, Theme, tint};
use crate::ui::dialog;
use crate::ui::text::*;
use crate::util::locale::width as sw;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

mod form;
mod home;
mod overlays;
mod permission;
mod prompt;
mod prompt_render;
mod prompt_status;
mod session;
mod sidebar;

static SLINE_BLANK: SLine = SLine {
    segs: Vec::new(),
    bg: None,
    click: None,
    image: None,
};

fn pad(n: usize) -> Seg {
    Seg::new(" ".repeat(n), Style::default())
}

fn s(text: impl Into<String>, c: Rgba) -> Seg {
    Seg::new(text, fg(c))
}

/// Click target of the visible toast.
pub const TOAST_CLICK: &str = "toast.activate";
/// The prompt footer's `N subagents · M shells`, followed by the composer tab it opens.
pub const LIVE_CLICK: &str = "session.child.first:";

impl App {
    /// Render the whole UI.
    pub fn draw(&mut self, f: &mut Frame) {
        self.inline_video_active = false;
        // Integration dialogs that left the stack cancel their sign-in attempts.
        self.integration_reconcile();
        self.refresh_btw_links();
        let area = f.area();
        if self.dirty || (area.width, area.height) != self.size {
            self.render_rev += 1;
        }
        self.size = (area.width, area.height);
        self.hits.clear();
        self.image_hits.clear();
        self.dialog_hits.clear();
        self.dialog_rect = None;
        self.pip_rect = None;
        self.gfx.set_term(area.width, area.height);
        let t = self.theme().clone();
        let buf = f.buffer_mut();
        fill(buf, area, t.background.base.tui_or_reset());
        let mut cursor: Option<(u16, u16)> = None;
        self.acknowledge_view();
        let main = self.draw_tabs_frame(buf, area, &t);
        if !self.resolving {
            match self.route.clone() {
                Route::Home => self.draw_home(buf, main, &t, &mut cursor),
                Route::Session(id) => self.draw_session(buf, main, &t, &id, &mut cursor),
                Route::Plugin(name) => self.draw_plugin(buf, area, &t, &name),
            }
        }
        self.draw_tab_menu(buf, area, &t);
        // 2.2.7 (#60249): the host terminal draws its cursor above every cell, so a toast covering the prompt's
        // cursor hides it (a dialog's cursor, set afterwards, is kept).
        if let Some(r) = self.draw_toast(buf, area, &t)
            && cursor.is_some_and(|(x, y)| x >= r.x && x < r.right() && y >= r.y && y < r.bottom())
        {
            cursor = None;
        }
        // The execute detail follows its live tool part; the usage dialogs follow the limits.
        self.refresh_execute_dialog();
        self.refresh_usage_dialog();
        // The focused input's cursor (`cursorStyle` / `cursorColor`): the prompt by default.
        let mut look = cursor.map(|_| (self.config.cursor_decscusr(), t.text.base));
        if self.right_focus && self.terminal_visible().is_some() {
            // The embedded terminal draws its own cursor.
            look = None;
        }
        self.prepare_image_dialog();
        self.prepare_media_frame();
        if let Some(mut d) = self.dialogs.pop() {
            let kb = self.keybinds.clone();
            let (rect, hits, c) =
                dialog::render(buf, area, &mut d, &t, &kb, self.config.new_designs());
            let image = matches!(d.body, dialog::Body::Image(_));
            let media = matches!(d.body, dialog::Body::Media(_));
            // Locate the seek bar row (media_lines index 6) for mouse scrubbing.
            self.seek_bar_rect = match &d.body {
                dialog::Body::Media(v)
                    if v.current_is_video() && v.duration_ms.is_some_and(|d| d > 0) =>
                {
                    let elapsed = crate::app::media::format_duration(v.position_ms as f64 / 1000.0);
                    let total =
                        crate::app::media::format_duration(v.duration_ms.unwrap() as f64 / 1000.0);
                    crate::app::media::seek_bar_layout(rect.width as usize, &elapsed, &total).map(
                        |(offset, bar_w)| {
                            ratatui::layout::Rect::new(
                                rect.x + offset as u16,
                                rect.y + 1 + 6,
                                bar_w,
                                1,
                            )
                        },
                    )
                }
                _ => None,
            };
            let dt = t.dialog();
            look = c.map(|_| {
                let color = match &d.body {
                    // `DialogPrompt`: `text.base`, or the disabled form-field background while busy.
                    dialog::Body::Prompt(p) if p.busy.is_some() => dt.background.formfield.disabled,
                    dialog::Body::Prompt(_) => dt.text.base,
                    dialog::Body::Select(sel)
                        if self.config.new_designs()
                            && sel.search_in_title
                            && sel.render_filter =>
                    {
                        dt.text.base
                    }
                    // `DialogSelect`'s search input and the integration form's typed answer.
                    _ => dt.text.formfield.focused,
                };
                (self.config.cursor_decscusr(), color)
            });
            self.dialogs.push(d);
            self.dialog_hits = hits;
            self.dialog_rect = Some(rect);
            cursor = c;
            if image {
                self.draw_image_dialog(buf, rect, area);
            }
            if media {
                self.draw_media_frame(buf, rect, false);
            }
        }
        self.draw_media_frame(buf, area, true);
        self.cursor_look = look;
        self.draw_reconnecting(buf, area, &t);
        self.draw_migration(buf, area, &t);
        let spinner = self.spinner_frame();
        replace_spinners(buf, spinner);
        let mut last = buf.clone();
        if !self.gfx.placements().is_empty() {
            // Selections copy an image's cells as blanks.
            for cell in last
                .content
                .iter_mut()
                .filter(|c| c.symbol() == crate::graphics::frame::MARKER)
            {
                cell.set_symbol(" ");
            }
        }
        self.last_frame = Some(last);
        self.draw_selection(buf);
        if let Some((x, y)) = cursor {
            f.set_cursor_position((x, y));
        }
        self.frame_cursor = cursor;
        self.fetch_wanted_images();
    }

    fn draw_plugin(&mut self, buf: &mut Buffer, area: Rect, t: &Theme, name: &str) {
        match name {
            "diff" => self.draw_diff(buf, area, t),
            "stats" => self.draw_stats(buf, area, t),
            _ => {
                let msg = format!("Unknown plugin route: {name}");
                let y = area.y + area.height / 2;
                let x = area.x + area.width.saturating_sub(sw(&msg) as u16) / 2;
                put(
                    buf,
                    x,
                    y.saturating_sub(1),
                    &msg,
                    fg(t.text.feedback.warning.base),
                    sw(&msg),
                );
                let go = " go home ";
                let gx = area.x + area.width.saturating_sub(9) / 2;
                put(
                    buf,
                    gx,
                    y + 1,
                    go,
                    fg(t.text.action.primary.hovered).bg(t.background.action.primary.hovered.tui()),
                    9,
                );
                self.hits.push((
                    Rect::new(gx, y + 1, 9, 1),
                    Click::Custom("session.new".into()),
                ));
            }
        }
    }

    // ---- home --------------------------------------------------------------
}

/// KnightRider "blocks" spinner: 8 cells, `■` active / `⬝` inactive.
fn knight_rider(frame: usize, color: Rgba, t: &Theme) -> Vec<Seg> {
    let width = 8usize;
    let cycle = (width - 1) * 2;
    let p = frame % cycle;
    let head = if p < width { p } else { cycle - p };
    (0..width)
        .map(|i| {
            let d = head.abs_diff(i);
            if d == 0 {
                Seg::new("■", fg(color))
            } else if d <= 2 {
                Seg::new(
                    "■",
                    fg(tint(
                        t.background.base,
                        color,
                        0.6_f64.powi(d as i32).max(0.3),
                    )),
                )
            } else {
                Seg::new("⬝", fg(tint(t.background.base, color, 0.3)))
            }
        })
        .collect()
}

pub(super) fn replace_spinners(buf: &mut Buffer, frame: &str) {
    let glyph = SPINNER_GLYPH.to_string();
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if buf[(x, y)].symbol() == glyph {
                buf[(x, y)].set_symbol(frame);
            }
        }
    }
}

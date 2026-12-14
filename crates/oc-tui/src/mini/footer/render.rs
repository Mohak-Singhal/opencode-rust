//! The footer frame: startup row, composer/panel/blocker, autocomplete, and the statusline.

use super::Footer;
use crate::mini::cell::{Buffer, Color, Glyph, StyledChunk};
use crate::mini::footer_width::Tone;
use crate::mini::menu::{FOOTER_MENU_ROWS, MenuView};
use crate::mini::split::CursorReq;
use crate::mini::text::{WrapMode, layout};
use crate::mini::types::{FooterView, PromptRoute};
use crate::mini::{motion, splash};
use std::time::Instant;

impl Footer {
    /// Render the footer frame at the current height.
    pub fn render(&mut self, now: Instant) -> (Buffer, Option<CursorReq>) {
        self.now = now;
        let width = self.term_width.max(1);
        let height = self.height.max(1);
        let mut buf = Buffer::new(width as u16, height as u16);
        let bg = self.theme.background;
        for c in buf.cells.iter_mut() {
            c.glyph = Glyph::Text(" ".into());
            c.bg = bg;
            c.fg = Color::WHITE;
        }
        let mut y = 0usize;
        let mut cursor: Option<(usize, usize)> = None;
        // Startup row.
        if let Some((version, detail)) = self.startup.clone() {
            let l = splash::entry_splash_layout(width, &version, Some(&detail), self.settings.mono);
            let mut x = 0;
            let label = if let Some(rest) = l.label.strip_prefix('\u{25aa}') {
                let m = motion::seed_launch();
                let age = now.duration_since(self.startup_at).as_secs_f64() * 1000.0;
                let (glyph, level) = if self.animations {
                    let f = motion::one_cell_frame(&m, age);
                    (f.glyph, f.level)
                } else {
                    ("\u{25aa}".into(), 1.0)
                };
                let c = self.theme.splash.right;
                let color = Color {
                    a: (c.a as f64 * level).round() as u8,
                    ..c
                };
                buf.set_blend(0, 0, Glyph::Text(glyph), color, Color::TRANSPARENT, 0);
                x = 1;
                rest.to_string()
            } else {
                l.label.clone()
            };
            buf.draw_chunks(
                x,
                0,
                &[
                    StyledChunk::plain(label, self.theme.splash.right),
                    StyledChunk::plain(l.metadata, self.theme.splash.left),
                ],
                width.saturating_sub(x as usize),
            );
            y += 1;
        }
        if self.panel_open() || self.inspecting() {
            y += 1;
        }
        let theme = self.theme.footer.clone();
        let mono = self.settings.mono;
        if self.inspecting() {
            let rows = height.saturating_sub(y);
            let tab = self.selected_tab().cloned();
            let index = match &self.route {
                PromptRoute::Subagent(id) => self
                    .subagent
                    .tabs
                    .iter()
                    .position(|t| &t.session_id == id)
                    .map(|i| i + 1)
                    .unwrap_or(0),
                _ => 0,
            };
            let detail = tab
                .as_ref()
                .and_then(|t| self.subagent.details.get(&t.session_id))
                .cloned()
                .unwrap_or_default();
            let interrupt =
                Some(self.shortcut("composer.subagent.interrupt")).filter(|s| !s.is_empty());
            self.inspector.render(
                &mut buf,
                y,
                width,
                rows,
                &self.theme,
                tab.as_ref(),
                index,
                self.subagent.tabs.len(),
                &detail,
                interrupt.as_deref(),
                self.settings.shell_output,
                mono,
            );
            return (buf, None);
        }
        match self.view.clone() {
            FooterView::Permission(p) => {
                let rows = height.saturating_sub(y);
                let directory = self.directory.clone();
                if let Some(b) = self.permission.as_mut() {
                    cursor = b.render(
                        &mut buf,
                        y,
                        width,
                        rows,
                        &theme,
                        &self.theme.block,
                        &p,
                        Some(&directory),
                        mono,
                    );
                }
            }
            FooterView::Form(f) => {
                let rows = height.saturating_sub(y);
                if let Some(b) = self.form.as_mut() {
                    cursor = b.render(&mut buf, y, width, rows, &theme, &f, mono);
                }
            }
            FooterView::Prompt => {
                if self.panel.is_some() {
                    let d = self.panel_data();
                    let th = self.term_height;
                    let mut panel = self.panel.take().expect("panel checked is_some above");
                    panel.sync(&d, th);
                    cursor = Some(panel.render(&mut buf, y, width, th, &theme, &d, mono));
                    self.panel = Some(panel);
                } else if self.route == PromptRoute::Composer {
                    let l = self.prompt_layout();
                    let rail = if self.composer.shell {
                        theme.formfield_focused_text
                    } else {
                        self.agent_color()
                    };
                    let placeholder = self.composer.placeholder(self.state.first, mono);
                    let (cx, cy) = self.composer.render(
                        &mut buf,
                        y,
                        width,
                        &l,
                        rail,
                        theme.text,
                        theme.muted,
                        mono,
                        &placeholder,
                    );
                    cursor = Some((cx, cy));
                    // A preview that can't be decoded says so (`<text fg={muted}>No preview</text>`).
                    for (uri, x, py, w, _) in self.composer.placed.clone() {
                        if self.images.failed(&uri) {
                            buf.draw_chunks(
                                x as i32,
                                py as i32,
                                &[StyledChunk::plain("No preview", theme.muted)],
                                w as usize,
                            );
                        }
                    }
                    let text_rows = self.composer.shown_rows(&l);
                    y += l.padding * 2 + text_rows + l.images;
                    if self.composer.visible() {
                        let options = self.composer.options(self, self.term_width);
                        let items: Vec<_> = options.iter().map(|o| o.item.clone()).collect();
                        let limit = l.menu.max(1);
                        self.composer
                            .menu
                            .reconcile(items.len() as i64, limit as i64);
                        let rows = self.composer.menu.rows(items.len(), limit);
                        let mut view = MenuView::new(&items, self.composer.menu, rows);
                        view.limit = FOOTER_MENU_ROWS;
                        view.border = false;
                        view.padding_left = 2;
                        view.padding_right = 2;
                        view.mono = mono;
                        view.render(&mut buf, y, width, &theme);
                    } else {
                        self.render_statusline(&mut buf, y, width, now);
                    }
                }
            }
        }
        // The prompt textarea takes the configured style and `theme.text`; the panel input and the permission and
        // form textareas keep OpenTUI's default (blinking block) in the focused form-field text color.
        let (style, color) = match self.view {
            FooterView::Prompt if self.panel.is_none() && self.route == PromptRoute::Composer => {
                (self.cursor_style, theme.text)
            }
            _ => (1, theme.formfield_focused_text),
        };
        let color = Some((color.r, color.g, color.b));
        let cursor = cursor
            .filter(|_| !self.is_closed())
            .map(|(x, y)| CursorReq {
                x: x as u16,
                y: y as u16,
                style,
                color,
            });
        (buf, cursor)
    }

    fn render_statusline(&self, buf: &mut Buffer, y: usize, width: usize, now: Instant) {
        let sections = self.status_sections();
        let mut x = 0usize;
        if self.busy() {
            let motion = if self.settings.mono {
                motion::seed_mono()
            } else {
                motion::work_spinner(&self.settings.work_spinner)
            };
            let age = self
                .busy_since
                .map(|t| now.duration_since(t).as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let (glyph, level) = if self.animations {
                motion::spinner_frame(&motion, age, !self.settings.mono)
            } else {
                (
                    if self.settings.mono {
                        "*".into()
                    } else {
                        "\u{25aa}".into()
                    },
                    1.0,
                )
            };
            let c = self.agent_color();
            let color = Color {
                a: (c.a as f64 * level).round() as u8,
                ..c
            };
            buf.set_blend(
                0,
                y as i32,
                Glyph::Text(glyph),
                color,
                Color::TRANSPARENT,
                0,
            );
            x = 2;
        }
        if sections.is_empty() {
            return;
        }
        let t = &self.theme.footer;
        let status_color = self.status_color();
        let agent = self.agent_color();
        let mut chunks = Vec::new();
        for (i, s) in sections.iter().enumerate() {
            if i > 0 {
                chunks.push(StyledChunk::plain(
                    if self.settings.mono { " - " } else { " · " },
                    t.muted,
                ));
            }
            for (text, tone) in &s.parts {
                let fg = match tone {
                    Tone::Text => t.text,
                    Tone::Muted => t.muted,
                    Tone::Agent => agent,
                    Tone::Status => status_color,
                };
                chunks.push(StyledChunk::plain(text.clone(), fg));
            }
        }
        let w = self.status_width();
        let rows = self.status_rows();
        for (i, l) in layout(&chunks, w, WrapMode::Word, false)
            .iter()
            .take(rows)
            .enumerate()
        {
            buf.draw_chunks(x as i32, (y + i) as i32, &l.chunks, width.saturating_sub(x));
        }
    }
}

//! The home screen.

use super::{pad, s};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{Click, SLine, Seg, draw_lines, fill};
use crate::util::locale::width as sw;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

impl App {
    pub(super) fn draw_home(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
        cursor: &mut Option<(u16, u16)>,
    ) {
        let w = area.width;
        let h = area.height;
        let padx = if w < 44 { 1 } else { 2 };
        let footer_visible = h >= 14 && w >= 44;
        let footer_h = if footer_visible {
            if h < 16 { 1 } else { 3 }
        } else {
            0
        };
        let logo = crate::ui::view_helpers::logo(t, w, h);
        let prompt_w = (w.saturating_sub(padx * 2)).min(75);
        let prompt_lines = self.prompt_lines(t, prompt_w as usize);
        let prompt_h = prompt_lines.0.len() as u16;
        let body_h = h.saturating_sub(footer_h);
        // `UpdateNotification`: one row between the logo's spacer and the prompt.
        let notice = self.update_notification_segs();
        let fixed = logo.len() as u16 + 1 + 1 + prompt_h + u16::from(notice.is_some());
        let spacer3 = 3.min(body_h.saturating_sub(fixed));
        let free = body_h.saturating_sub(fixed + spacer3);
        let top = free / 2;
        let mut y = area.y + top + spacer3;
        let logo_w = logo.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
        // The upstream centered flex row rounds half cells outward.
        let lx = area.x + w.saturating_sub(logo_w).div_ceil(2);
        for l in &logo {
            draw_lines(
                buf,
                Rect::new(lx, y, logo_w.min(w), 1),
                std::slice::from_ref(l),
                0,
                "",
            );
            y += 1;
        }
        y += 1; // spacer
        if let Some(segs) = notice {
            let nw = (segs.iter().map(|x| x.width()).sum::<usize>() as u16).min(w);
            let row_w = logo_w.min(w).max(nw);
            let row_x = area.x + w.saturating_sub(row_w) / 2;
            draw_lines(
                buf,
                Rect::new(row_x + row_w.saturating_sub(nw) / 2, y, nw, 1),
                &[SLine::new(segs)],
                0,
                "",
            );
            self.hits.push((
                Rect::new(row_x, y, row_w, 1),
                Click::Custom(super::super::update::NOTIFICATION_CLICK.into()),
            ));
            y += 1;
        }
        y += 1; // prompt paddingTop
        // Yoga rounds the centered offset half up.
        let px = area.x + w.saturating_sub(prompt_w).div_ceil(2);
        let prect = Rect::new(
            px,
            y.min(area.bottom().saturating_sub(prompt_h)),
            prompt_w,
            prompt_h.min(area.height),
        );
        self.render_prompt(buf, prect, t, prompt_lines, cursor);
        // Home footer (the `opencode.home.footer` built-in).
        if footer_visible && self.builtin_active("opencode.home.footer") {
            let fy = area.bottom() - footer_h + if h < 16 { 0 } else { 1 };
            let mut left: Vec<Seg> = Vec::new();
            let servers = self.loc().and_then(|l| l.mcp.clone()).unwrap_or_default();
            if !servers.is_empty() {
                let failed = servers
                    .iter()
                    .filter(|s| s.status.status == "failed")
                    .count();
                let connected = servers
                    .iter()
                    .filter(|s| s.status.status == "connected")
                    .count();
                if failed > 0 {
                    left.push(s("⊙ ", t.text.feedback.error.base));
                    left.push(s(format!("{failed} MCP failed"), t.text.base));
                } else {
                    left.push(s(
                        "⊙ ",
                        if connected > 0 {
                            t.text.feedback.success.base
                        } else {
                            t.text.muted
                        },
                    ));
                    left.push(s(format!("{} MCP", servers.len()), t.text.base));
                }
                if w >= 64 {
                    left.push(s(" /mcps", t.text.muted));
                }
            }
            let mut segs = vec![pad(2)];
            segs.extend(left);
            if w >= 64 {
                let version = self.opts.version.clone();
                let used: usize = segs.iter().map(|x| x.width()).sum();
                segs.push(pad((w as usize).saturating_sub(used + sw(&version) + 2)));
                segs.push(s(version, t.text.muted));
            }
            draw_lines(
                buf,
                Rect::new(area.x, fy, w, 1),
                &[SLine::new(segs).on_click(Some(Click::Custom("mcp.list".into())))],
                0,
                "",
            );
        }
        // Global form prompt overlay on home.
        if self.active_form().is_some() {
            let lines = self.form_lines(t, (w as usize).saturating_sub(4));
            let fh = (lines.len() as u16).min(h);
            let r = Rect::new(
                area.x + 2,
                area.bottom().saturating_sub(fh + 1),
                w.saturating_sub(4),
                fh,
            );
            fill(buf, r, t.background.base.tui());
            draw_lines(buf, r, &lines, 0, "");
        }
    }
}

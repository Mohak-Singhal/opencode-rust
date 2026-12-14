//! Toasts and the reconnecting overlay.

use super::{TOAST_CLICK, pad, s};
use crate::api::sse::ConnStatus;
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{
    Click, SLine, SPINNER_GLYPH, Seg, Wrap, bold, dim, draw_lines, fg, fill, put, wrap,
};
use crate::util::locale::{self, width as sw};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

impl App {
    /// Draw the toast; returns its box (side borders included).
    pub(in crate::app) fn draw_toast(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        t: &Theme,
    ) -> Option<Rect> {
        let toast = self.toast.clone()?;
        let max_w = 60.min(area.width.saturating_sub(6)) as usize;
        let border = match toast.variant.as_str() {
            "error" => t.text.feedback.error.base,
            "warning" => t.text.feedback.warning.base,
            "success" => t.text.feedback.success.base,
            _ => t.text.feedback.info.base,
        };
        let bg = t.background.raised.high;
        let inner = max_w.saturating_sub(6).max(1);
        let affordance = match &toast.action {
            Some((label, _)) => format!("› {label}"),
            None => "x".into(),
        };
        // The toast shrinks to its content (up to the max width): the message, or the title row, with
        // the affordance two cells after the text.
        let more =
            (!self.toast_queue.is_empty()).then(|| format!("+{} more", self.toast_queue.len()));
        let more_w = more.as_deref().map(sw).unwrap_or(0);
        let aw = sw(&affordance);
        let mut body: Vec<SLine> = Vec::new();
        let content_w;
        if let Some(title) = &toast.title {
            let tw = inner.saturating_sub(aw + 2);
            let title = locale::truncate_width(title, tw);
            let message: Vec<SLine> =
                wrap(&[s(toast.message.clone(), t.text.base)], inner, Wrap::Word)
                    .into_iter()
                    .map(SLine::new)
                    .collect();
            let message_w = message.iter().map(|l| l.width()).max().unwrap_or(0);
            content_w = (sw(&title) + 2 + aw).max(message_w).max(more_w).min(inner);
            let gap = content_w.saturating_sub(sw(&title) + aw);
            body.push(SLine::new(vec![
                Seg::new(title, bold(fg(t.text.base))),
                pad(gap),
                s(affordance.clone(), t.text.muted),
            ]));
            body.push(SLine::blank());
            body.extend(message);
        } else {
            let mw = inner.saturating_sub(aw + 2).max(1);
            let lines = wrap(&[s(toast.message.clone(), t.text.base)], mw, Wrap::Word);
            let text_w = lines
                .iter()
                .map(|l| l.iter().map(|x| x.width()).sum::<usize>())
                .max()
                .unwrap_or(0);
            content_w = (text_w + 2 + aw).max(more_w).min(inner);
            for (i, l) in lines.into_iter().enumerate() {
                let mut l = SLine::new(l);
                if i == 0 {
                    let used = l.width();
                    l.segs.push(pad(content_w.saturating_sub(used + aw)));
                    l.segs.push(s(affordance.clone(), t.text.muted));
                }
                body.push(l);
            }
        }
        if let Some(more) = more {
            body.push(SLine::blank());
            body.push(SLine::new(vec![s(more, t.text.muted)]));
        }
        let content_w = content_w.max(1);
        let w = (content_w + 6) as u16;
        let h = (body.len() + 2) as u16;
        let x = area.right().saturating_sub(w + 2);
        let y = area.y + 1;
        let rect = Rect::new(x, y, w, h);
        // The border sits on the outer box, which has no background: its cells keep what is underneath.
        fill(buf, Rect::new(x + 1, y, w.saturating_sub(2), h), bg.tui());
        for yy in rect.y..rect.bottom() {
            put(buf, rect.x, yy, "┃", fg(border), 1);
            put(buf, rect.right() - 1, yy, "┃", fg(border), 1);
        }
        draw_lines(
            buf,
            Rect::new(x + 3, y + 1, w.saturating_sub(6), h.saturating_sub(2)),
            &body,
            0,
            "",
        );
        // A click on the toast dismisses it and runs its action (`toast.activate`); it sits above everything else.
        self.hits
            .insert(0, (rect, Click::Custom(TOAST_CLICK.into())));
        Some(rect)
    }

    pub(in crate::app) fn draw_reconnecting(&mut self, buf: &mut Buffer, area: Rect, t: &Theme) {
        if self.connection == ConnStatus::Connected {
            return;
        }
        let delay = if self.connection == ConnStatus::Reconnecting && self.ever_connected {
            1000
        } else {
            5000
        };
        if self.connection_since.elapsed().as_millis() < delay {
            return;
        }
        dim(buf, area, 150, t.background.base);
        let w = 48.min((area.width as f64 * 0.9) as u16);
        // `<Reconnecting managed={client.restart !== undefined} />`
        let (title, detail) = if self.opts.service.is_some() {
            (
                "Restarting service…",
                "Your session will resume automatically.",
            )
        } else {
            (
                "Connection lost…",
                "Reconnecting to the server automatically.",
            )
        };
        let lines = vec![
            SLine::new(vec![s(format!("{SPINNER_GLYPH} {title}"), t.text.base)]),
            SLine::blank(),
            SLine::new(vec![s(detail, t.text.muted)]),
        ];
        let h = 5;
        let rect = Rect::new(
            area.x + (area.width.saturating_sub(w)) / 2,
            area.y + (area.height.saturating_sub(h)) / 2,
            w,
            h,
        );
        fill(buf, rect, t.background.raised.base.tui());
        draw_lines(
            buf,
            Rect::new(rect.x + 2, rect.y + 1, w.saturating_sub(4), 3),
            &lines,
            0,
            "",
        );
    }
}

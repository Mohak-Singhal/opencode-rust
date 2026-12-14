//! Rendering of the form body: field list, choices, text areas, and the scroll view.

use super::FormBody;
use crate::mini::blocker::{draw_rows, scroll_view, text_rows};
use crate::mini::cell::{Buffer, Color, StyledChunk};
use crate::mini::form_shared::{
    form_confirm, form_current, form_placeholder, form_single, form_unsupported, form_visible_count,
};
use crate::mini::text::{WrapMode, layout};
use crate::mini::theme::FooterTheme;
use crate::mini::types::MiniForm;
use crate::ui::form as uf;
use crate::util::locale::width as sw;
use serde_json::Value;

/// The geometry and form state every render step reads.
pub(super) struct View<'a> {
    pub(super) t: &'a FooterTheme,
    pub(super) f: &'a MiniForm,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) mono: bool,
    pub(super) compact: bool,
    pub(super) pl: usize,
    pub(super) inner: usize,
    pub(super) cw: usize,
    pub(super) unsupported: Option<String>,
    pub(super) confirm: bool,
    pub(super) current: Option<Value>,
    pub(super) editing: bool,
}

impl FormBody {
    // reason: many independent inputs; kept as a flat parameter list like its callers.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        y: usize,
        width: usize,
        height: usize,
        t: &FooterTheme,
        f: &MiniForm,
        mono: bool,
    ) -> Option<(usize, usize)> {
        let compact = width < 56 || height < 12;
        let (pl, pr, pt, pb) = if compact { (0, 0, 0, 0) } else { (2, 3, 1, 1) };
        buf.fill_rect(0, y as i32, width as i32, height as i32, t.surface);
        let inner = width.saturating_sub(pl + pr);
        let bottom = y + height - pb;
        let mut row = y + pt;
        let v = View {
            t,
            f,
            width,
            height,
            mono,
            compact,
            pl,
            inner,
            cw: inner.saturating_sub(if mono { 0 } else { 1 }),
            unsupported: form_unsupported(&f.form),
            confirm: form_confirm(&f.form, &self.state),
            current: form_current(&f.form, &self.state).cloned(),
            editing: self.editing(f),
        };
        self.draw_title(buf, &v, row);
        row += 1 + if compact { 0 } else { 1 };
        let area_bottom = self.draw_footer(buf, &v, bottom);
        // Scroll content.
        let gap = if compact { 0 } else { 1 };
        let blocks = self.content_blocks(&v);
        let content_h: usize =
            blocks.iter().map(|b| b.height()).sum::<usize>() + gap * blocks.len().saturating_sub(1);
        let editing_area = v.unsupported.is_none()
            && v.current
                .as_ref()
                .is_some_and(|c| uf::kind(c) != "external")
            && v.editing;
        let mut cursor = None;
        let mut area_h = 0;
        if editing_area {
            self.sync_area_if_idle(f);
            let maxh = 1.max(3.min(height.saturating_sub(6)));
            area_h = self
                .area
                .rows(inner, t.formfield_focused_text)
                .len()
                .clamp(1, maxh);
        }
        let (view_h, text_y) = if !compact && editing_area {
            let vh = content_h.min(height.saturating_sub(9).max(1));
            (vh, row + vh + 1)
        } else if editing_area {
            let ty = area_bottom.saturating_sub(area_h);
            (ty.saturating_sub(row), ty)
        } else {
            (area_bottom.saturating_sub(row), 0)
        };
        let scrollbar = (!mono).then_some((t.surface, t.line, false));
        scroll_view(
            buf,
            pl,
            row,
            inner,
            view_h,
            &blocks,
            gap,
            self.scroll,
            scrollbar,
            0,
            if mono { 0 } else { 1 },
        );
        if editing_area {
            cursor = Some(self.draw_text_area(buf, &v, text_y, area_h));
        }
        cursor
    }

    /// The marker, the title, and the `n/m` or `Review` counter.
    fn draw_title(&self, buf: &mut Buffer, v: &View, row: usize) {
        let (t, f) = (v.t, v.f);
        let mut x = v.pl;
        buf.draw_chunks(
            x as i32,
            row as i32,
            &[StyledChunk::plain(
                if v.mono { "*" } else { "◆" },
                if v.unsupported.is_some() {
                    t.warning
                } else {
                    t.question
                },
            )],
            1,
        );
        x += 2;
        let counter = if v.unsupported.is_none() && !form_single(&f.form) {
            Some(if v.confirm {
                "Review".to_string()
            } else {
                format!(
                    "{}/{}",
                    (self.state.field + 1).min(form_visible_count(&f.form, &self.state)),
                    form_visible_count(&f.form, &self.state)
                )
            })
        } else {
            None
        };
        let title_w = v
            .inner
            .saturating_sub(2 + counter.as_ref().map(|c| sw(c) + 1).unwrap_or(0));
        let title = layout(
            &[StyledChunk::plain(f.form.title.clone(), t.text)],
            title_w.max(1),
            WrapMode::None,
            true,
        );
        let tw = title.first().map(|l| l.width).unwrap_or(0);
        if let Some(l) = title.first() {
            buf.draw_chunks(x as i32, row as i32, &l.chunks, title_w);
        }
        if let Some(c) = counter {
            buf.draw_chunks(
                (x + tw + 1) as i32,
                row as i32,
                &[StyledChunk::plain(c, t.muted)],
                v.inner,
            );
        }
    }

    /// Draw the footer hints (and, when compact, the error row above them); returns the content area's bottom.
    fn draw_footer(&self, buf: &mut Buffer, v: &View, bottom: usize) -> usize {
        let t = v.t;
        let action = self.footer_action(v);
        let footer_rows = if v.compact {
            self.compact_footer_rows(v, &action)
        } else {
            self.wide_footer_rows(v, &action)
        };
        let fh = footer_rows.len();
        let footer_top = bottom.saturating_sub(fh);
        draw_rows(buf, v.pl, footer_top, &footer_rows, v.inner, bottom);
        let mut area_bottom = footer_top;
        if v.compact && !self.state.error.is_empty() {
            area_bottom = area_bottom.saturating_sub(1);
            let e = layout(
                &[StyledChunk::plain(self.state.error.clone(), t.error)],
                v.inner.max(1),
                WrapMode::None,
                true,
            );
            if let Some(l) = e.first() {
                buf.draw_chunks(v.pl as i32, area_bottom as i32, &l.chunks, v.inner);
            }
        }
        area_bottom
    }

    /// What enter does now: the word after `enter` in the footer.
    fn footer_action(&self, v: &View) -> String {
        if v.confirm {
            "submit".to_string()
        } else if v.editing {
            "save".into()
        } else if let Some(field) = v.current.as_ref().filter(|c| uf::kind(c) == "external") {
            let key = uf::key(field);
            if self.state.answers.get(&key) == Some(&Value::Bool(true)) {
                if form_single(&v.f.form) {
                    "submit".into()
                } else {
                    "next".into()
                }
            } else if self.state.external_ready.contains(&key) {
                if v.width < 24 {
                    "done".into()
                } else {
                    "acknowledge".into()
                }
            } else {
                "open URL".into()
            }
        } else {
            "choose".into()
        }
    }

    /// The compact footer: hint parts in a wrapping flex row with a one-column gap.
    fn compact_footer_rows(&self, v: &View, action: &str) -> Vec<Vec<StyledChunk>> {
        let (t, width) = (v.t, v.width);
        let rows_count = v
            .current
            .as_ref()
            .map(uf::rows)
            .map(|r| r.len())
            .unwrap_or(0);
        let mut footer_rows: Vec<Vec<StyledChunk>> = Vec::new();
        let mut parts: Vec<(String, Color)> = Vec::new();
        if v.unsupported.is_none() {
            parts.push(if self.state.submitting {
                ("submitting…".into(), t.running)
            } else {
                (format!("enter {action}"), t.muted)
            });
        }
        if !self.state.submitting {
            parts.push(("esc dismiss".into(), t.muted));
        }
        if !self.state.submitting && v.height >= 10 {
            parts.push((
                format!(
                    "{}pgup/pgdn scroll",
                    if width >= 56 && rows_count > 0 && !self.state.editing {
                        "up/down select  tab next  "
                    } else {
                        ""
                    }
                ),
                t.muted,
            ));
        }
        // A wrapping flex row with a one-column gap.
        let mut line: Vec<StyledChunk> = Vec::new();
        let mut lw = 0;
        for (p, fg) in parts {
            if lw > 0 && lw + 1 + sw(&p) > width {
                footer_rows.push(std::mem::take(&mut line));
                lw = 0;
            }
            if lw > 0 {
                line.push(StyledChunk::plain(" ", Color::WHITE));
                lw += 1;
            }
            if sw(&p) > width {
                for (i, r) in text_rows(&p, fg, width, WrapMode::Word)
                    .into_iter()
                    .enumerate()
                {
                    if i > 0 {
                        footer_rows.push(std::mem::take(&mut line));
                    }
                    line.extend(r);
                }
                lw = width;
                continue;
            }
            lw += sw(&p);
            line.push(StyledChunk::plain(p, fg));
        }
        if !line.is_empty() {
            footer_rows.push(line);
        }
        footer_rows
    }

    /// The full-size footer: one hint line with the error right-aligned on its first row.
    fn wide_footer_rows(&self, v: &View, action: &str) -> Vec<Vec<StyledChunk>> {
        let (t, inner) = (v.t, v.inner);
        let text = if self.state.submitting {
            "submitting…".to_string()
        } else if v.unsupported.is_some() {
            "esc dismiss".into()
        } else if v.confirm {
            "enter submit   esc dismiss".into()
        } else if v.editing {
            "enter save   esc dismiss".into()
        } else if v
            .current
            .as_ref()
            .is_some_and(|c| uf::kind(c) == "external")
        {
            format!("enter {action}   esc dismiss")
        } else if v.mono {
            "up/down select   enter choose   tab next   esc dismiss".into()
        } else {
            "↑↓ select   enter choose   tab next   esc dismiss".into()
        };
        let fg = if self.state.submitting {
            t.running
        } else {
            t.muted
        };
        let err_w = if self.state.error.is_empty() {
            0
        } else {
            sw(&self.state.error).min(inner / 2) + 1
        };
        let mut r = text_rows(&text, fg, inner.saturating_sub(err_w), WrapMode::Word);
        if !self.state.error.is_empty() {
            let e = layout(
                &[StyledChunk::plain(self.state.error.clone(), t.error)],
                err_w.saturating_sub(1).max(1),
                WrapMode::None,
                true,
            );
            if let (Some(first), Some(el)) = (r.first_mut(), e.first()) {
                let pad = inner
                    .saturating_sub(first.iter().map(|c| sw(&c.text)).sum::<usize>() + el.width);
                first.push(StyledChunk::plain(" ".repeat(pad), fg));
                first.extend(el.chunks.clone());
            }
        }
        r
    }

    /// Draw the text area being edited (or its placeholder); returns the cursor position.
    fn draw_text_area(
        &self,
        buf: &mut Buffer,
        v: &View,
        text_y: usize,
        area_h: usize,
    ) -> (usize, usize) {
        let (t, pl, inner) = (v.t, v.pl, v.inner);
        let rows = self.area.rows(inner, t.formfield_focused_text);
        buf.fill_rect(
            pl as i32,
            text_y as i32,
            inner as i32,
            area_h as i32,
            t.formfield_focused_bg,
        );
        if self.area.plain_text().is_empty() {
            let ph = form_placeholder(v.current.as_ref());
            buf.draw_chunks(
                pl as i32,
                text_y as i32,
                &[StyledChunk {
                    text: ph,
                    fg: t.muted,
                    bg: t.formfield_focused_bg,
                    attrs: 0,
                }],
                inner,
            );
        } else {
            for (i, r) in rows.iter().take(area_h).enumerate() {
                buf.draw_chunks(pl as i32, (text_y + i) as i32, &r.chunks, inner);
            }
        }
        let (cr, cc) = self.area.visual_cursor(inner);
        (pl + cc, text_y + cr.min(area_h - 1))
    }

    fn sync_area_if_idle(&mut self, f: &MiniForm) {
        if self.area.plain_text().is_empty() {
            self.sync_area(f);
        }
    }
}

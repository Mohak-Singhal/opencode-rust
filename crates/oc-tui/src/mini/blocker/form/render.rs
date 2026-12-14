//! Rendering of the form body: field list, choices, text areas, and the scroll view.

use super::FormBody;
use crate::mini::blocker::{Block, ChoiceRow, chunk_rows, draw_rows, scroll_view, text_rows};
use crate::mini::cell::{Buffer, Color, StyledChunk};
use crate::mini::form_shared::{
    form_confirm, form_current, form_display, form_placeholder, form_single, form_unsupported,
    form_visible_count, form_visible_fields,
};
use crate::mini::text::{WrapMode, layout};
use crate::mini::theme::FooterTheme;
use crate::mini::types::MiniForm;
use crate::ui::form as uf;
use crate::util::locale::width as sw;
use serde_json::Value;

impl FormBody {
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
        let unsupported = form_unsupported(&f.form);
        let confirm = form_confirm(&f.form, &self.state);
        let current = form_current(&f.form, &self.state).cloned();
        let editing = self.editing(f);
        // Title row.
        let mut x = pl;
        buf.draw_chunks(
            x as i32,
            row as i32,
            &[StyledChunk::plain(
                if mono { "*" } else { "◆" },
                if unsupported.is_some() {
                    t.warning
                } else {
                    t.question
                },
            )],
            1,
        );
        x += 2;
        let counter = if unsupported.is_none() && !form_single(&f.form) {
            Some(if confirm {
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
        let title_w = inner.saturating_sub(2 + counter.as_ref().map(|c| sw(c) + 1).unwrap_or(0));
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
                inner,
            );
        }
        row += 1 + if compact { 0 } else { 1 };
        // Footer hints.
        let action = if confirm {
            "submit".to_string()
        } else if editing {
            "save".into()
        } else if let Some(field) = current.as_ref().filter(|c| uf::kind(c) == "external") {
            let key = uf::key(field);
            if self.state.answers.get(&key) == Some(&Value::Bool(true)) {
                if form_single(&f.form) {
                    "submit".into()
                } else {
                    "next".into()
                }
            } else if self.state.external_ready.contains(&key) {
                if width < 24 {
                    "done".into()
                } else {
                    "acknowledge".into()
                }
            } else {
                "open URL".into()
            }
        } else {
            "choose".into()
        };
        let rows_count = current.as_ref().map(uf::rows).map(|r| r.len()).unwrap_or(0);
        let mut footer_rows: Vec<Vec<StyledChunk>> = Vec::new();
        if compact {
            let mut parts: Vec<(String, Color)> = Vec::new();
            if unsupported.is_none() {
                parts.push(if self.state.submitting {
                    ("submitting…".into(), t.running)
                } else {
                    (format!("enter {action}"), t.muted)
                });
            }
            if !self.state.submitting {
                parts.push(("esc dismiss".into(), t.muted));
            }
            if !self.state.submitting && height >= 10 {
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
        } else {
            let text = if self.state.submitting {
                "submitting…".to_string()
            } else if unsupported.is_some() {
                "esc dismiss".into()
            } else if confirm {
                "enter submit   esc dismiss".into()
            } else if editing {
                "enter save   esc dismiss".into()
            } else if current.as_ref().is_some_and(|c| uf::kind(c) == "external") {
                format!("enter {action}   esc dismiss")
            } else if mono {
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
                    let pad = inner.saturating_sub(
                        first.iter().map(|c| sw(&c.text)).sum::<usize>() + el.width,
                    );
                    first.push(StyledChunk::plain(" ".repeat(pad), fg));
                    first.extend(el.chunks.clone());
                }
            }
            footer_rows = r;
        }
        let fh = footer_rows.len();
        let footer_top = bottom.saturating_sub(fh);
        draw_rows(buf, pl, footer_top, &footer_rows, inner, bottom);
        let mut area_bottom = footer_top;
        if compact && !self.state.error.is_empty() {
            area_bottom = area_bottom.saturating_sub(1);
            let e = layout(
                &[StyledChunk::plain(self.state.error.clone(), t.error)],
                inner.max(1),
                WrapMode::None,
                true,
            );
            if let Some(l) = e.first() {
                buf.draw_chunks(pl as i32, area_bottom as i32, &l.chunks, inner);
            }
        }
        // Scroll content.
        let gap = if compact { 0 } else { 1 };
        let cw = inner.saturating_sub(if mono { 0 } else { 1 });
        let mut blocks: Vec<Block> = Vec::new();
        if let Some(m) = f
            .form
            .metadata
            .as_ref()
            .and_then(|m| m.get("message"))
            .and_then(|m| m.as_str())
        {
            blocks.push(Block {
                x: 0,
                rows: text_rows(m, t.muted, cw, WrapMode::Word),
                buf: None,
            });
        }
        if let Some(u) = &unsupported {
            blocks.push(Block {
                x: 0,
                rows: text_rows(u, t.warning, cw, WrapMode::Word),
                buf: None,
            });
            blocks.push(Block {
                x: 0,
                rows: text_rows(
                    "This request remains pending until you dismiss it.",
                    t.muted,
                    cw,
                    WrapMode::Word,
                ),
                buf: None,
            });
        }
        if unsupported.is_none() {
            if let Some(field) = current.as_ref().filter(|c| uf::kind(c) == "external") {
                let key = uf::key(field);
                let desc = field
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| uf::label(field));
                blocks.push(Block {
                    x: 0,
                    rows: text_rows(&desc, t.text, cw, WrapMode::Word),
                    buf: None,
                });
                blocks.push(Block {
                    x: 0,
                    rows: text_rows(
                        field
                            .get("url")
                            .and_then(|u| u.as_str())
                            .unwrap_or_default(),
                        t.link,
                        cw,
                        WrapMode::Word,
                    ),
                    buf: None,
                });
                let ack = self.state.answers.get(&key) == Some(&Value::Bool(true));
                let msg = if ack {
                    "Acknowledged"
                } else if self.state.external_ready.contains(&key) {
                    "Press enter to acknowledge completion"
                } else {
                    "Press enter to open the URL"
                };
                blocks.push(Block {
                    x: 0,
                    rows: text_rows(
                        msg,
                        if ack { t.selection } else { t.muted },
                        cw,
                        WrapMode::Word,
                    ),
                    buf: None,
                });
            } else if let Some(field) = current.as_ref().filter(|_| !confirm) {
                let multiple = uf::kind(field) == "multiselect";
                let desc = field
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| uf::label(field));
                let label = format!(
                    "{desc}{}{}",
                    if field.get("required").and_then(|r| r.as_bool()) == Some(true) {
                        " (required)"
                    } else {
                        ""
                    },
                    if multiple {
                        " (select all that apply)"
                    } else {
                        ""
                    }
                );
                blocks.push(Block {
                    x: 0,
                    rows: text_rows(&label, t.text, cw, WrapMode::Word),
                    buf: None,
                });
                if !uf::textual(field) && !self.state.editing {
                    let key = uf::key(field);
                    let value = self.state.answers.get(&key).cloned();
                    // (ordinal, main rows, description rows, inline description, active)
                    let mut items: Vec<ChoiceRow> = Vec::new();
                    for (i, (v, label, description)) in uf::rows(field).iter().enumerate() {
                        let active = self.state.selected == i;
                        let picked = match &value {
                            Some(Value::Array(a)) => a
                                .iter()
                                .any(|x| x.as_str() == Some(&crate::mini::util::js_string(v))),
                            Some(x) => x == v,
                            None => false,
                        };
                        let ordinal = if mono {
                            format!("{}{}.", if active { ">" } else { " " }, i + 1)
                        } else {
                            format!("{}.", i + 1)
                        };
                        let fg = if active {
                            t.formfield_focused_text
                        } else {
                            t.formfield_text
                        };
                        let mut main = vec![];
                        if multiple {
                            main.push(StyledChunk::plain(
                                format!("[{}] ", if picked { "x" } else { " " }),
                                if picked { t.selection } else { fg },
                            ));
                        }
                        main.push(StyledChunk::plain(label.clone(), fg));
                        if !multiple && picked {
                            main.push(StyledChunk::plain(" *", t.selection));
                        }
                        let ow = sw(&ordinal) + 1;
                        let avail = cw.saturating_sub(ow);
                        let inline = description.as_ref().is_some_and(|d| {
                            sw(&ordinal)
                                + 2
                                + sw(label)
                                + if multiple {
                                    4
                                } else if picked {
                                    2
                                } else {
                                    0
                                }
                                + sw(d)
                                <= width
                                    .saturating_sub(if compact { 0 } else { 5 })
                                    .saturating_sub(if mono { 0 } else { 1 })
                        });
                        if inline {
                            items.push((
                                ordinal,
                                chunk_rows(&main, avail, WrapMode::Word),
                                vec![],
                                Some(vec![StyledChunk::plain(
                                    description.clone().unwrap(),
                                    t.muted,
                                )]),
                                active,
                            ));
                        } else {
                            let d = description
                                .as_ref()
                                .map(|d| text_rows(d, t.muted, avail, WrapMode::Word))
                                .unwrap_or_default();
                            items.push((
                                ordinal,
                                chunk_rows(&main, avail, WrapMode::Word),
                                d,
                                None,
                                active,
                            ));
                        }
                    }
                    if uf::custom(field) {
                        let n = uf::rows(field).len();
                        let active = self.state.selected == n;
                        let fg = if active {
                            t.formfield_focused_text
                        } else {
                            t.formfield_text
                        };
                        let ordinal = if mono {
                            format!("{}{}.", if active { ">" } else { " " }, n + 1)
                        } else {
                            format!("{}.", n + 1)
                        };
                        let avail = cw.saturating_sub(sw(&ordinal) + 1);
                        items.push((
                            ordinal,
                            text_rows("Type your own answer", fg, avail, WrapMode::Word),
                            vec![],
                            None,
                            active,
                        ));
                    }
                    let total: usize = items.iter().map(|it| it.1.len() + it.2.len()).sum();
                    let mut opt = Buffer::new(cw.max(1) as u16, total.max(1) as u16);
                    let mut r = 0;
                    for (ordinal, main, desc, inline, active) in items {
                        let fg = if active {
                            t.formfield_focused_text
                        } else {
                            t.formfield_text
                        };
                        let h = main.len() + desc.len();
                        if active {
                            opt.fill_rect(0, r as i32, cw as i32, h as i32, t.formfield_focused_bg);
                        }
                        let ow = sw(&ordinal) + 1;
                        opt.draw_chunks(0, r as i32, &[StyledChunk::plain(ordinal, fg)], ow);
                        for (k, line) in main.iter().enumerate() {
                            opt.draw_chunks(ow as i32, (r + k) as i32, line, cw.saturating_sub(ow));
                        }
                        if let Some(d) = inline {
                            let mw: usize = main
                                .first()
                                .map(|l| l.iter().map(|c| sw(&c.text)).sum())
                                .unwrap_or(0);
                            opt.draw_chunks(
                                (ow + mw + 1) as i32,
                                r as i32,
                                &d,
                                cw.saturating_sub(ow + mw + 1),
                            );
                        }
                        for (k, line) in desc.iter().enumerate() {
                            opt.draw_chunks(
                                ow as i32,
                                (r + main.len() + k) as i32,
                                line,
                                cw.saturating_sub(ow),
                            );
                        }
                        r += h;
                    }
                    blocks.push(Block {
                        x: 0,
                        rows: vec![],
                        buf: Some(opt),
                    });
                }
            }
            if confirm {
                let mut rows = Vec::new();
                for field in form_visible_fields(&f.form, &self.state) {
                    let key = uf::key(field);
                    let v = if uf::kind(field) == "external" {
                        if self.state.answers.get(&key) == Some(&Value::Bool(true)) {
                            "acknowledged".to_string()
                        } else {
                            "required".into()
                        }
                    } else {
                        let d = form_display(field, self.state.answers.get(&key));
                        if d.is_empty() {
                            "(not answered)".into()
                        } else {
                            d
                        }
                    };
                    rows.extend(text_rows(
                        &format!("{}: {v}", uf::label(field)),
                        t.muted,
                        cw,
                        WrapMode::Word,
                    ));
                }
                blocks.push(Block {
                    x: 0,
                    rows,
                    buf: None,
                });
            }
        }
        if sw(&self.state.error) > width || self.state.error.contains('\n') {
            blocks.push(Block {
                x: 0,
                rows: text_rows(&self.state.error, t.error, cw, WrapMode::Word),
                buf: None,
            });
        }
        let content_h: usize =
            blocks.iter().map(|b| b.height()).sum::<usize>() + gap * blocks.len().saturating_sub(1);
        let editing_area = unsupported.is_none()
            && current.as_ref().is_some_and(|c| uf::kind(c) != "external")
            && editing;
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
            let rows = self.area.rows(inner, t.formfield_focused_text);
            buf.fill_rect(
                pl as i32,
                text_y as i32,
                inner as i32,
                area_h as i32,
                t.formfield_focused_bg,
            );
            if self.area.plain_text().is_empty() {
                let ph = form_placeholder(current.as_ref());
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
            cursor = Some((pl + cc, text_y + cr.min(area_h - 1)));
        }
        cursor
    }

    fn sync_area_if_idle(&mut self, f: &MiniForm) {
        if self.area.plain_text().is_empty() {
            self.sync_area(f);
        }
    }
}

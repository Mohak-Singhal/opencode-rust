//! Rendering of the permission dock: header, reject field, option buttons, hints, and the body scroll box.

use super::PermissionBody;
use crate::mini::blocker::{Block, chunk_rows, scroll_view, text_rows};
use crate::mini::cell::{Buffer, Color, StyledChunk, attr};
use crate::mini::permission_shared::{
    PermOption, Stage, permission_always_lines, permission_info, permission_label,
};
use crate::mini::structured;
use crate::mini::text::{WrapMode, layout};
use crate::mini::theme::{BlockTheme, FooterTheme};
use crate::mini::types::MiniPermission;
use crate::util::locale::{self, width as sw};

/// The dock geometry and state every render step reads.
struct Dock<'a> {
    t: &'a FooterTheme,
    width: usize,
    bottom: usize,
    compact: bool,
    mono: bool,
    busy: bool,
    stage: Stage,
}

impl PermissionBody {
    /// Render the dock into rows `[y, y + height)`.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        y: usize,
        width: usize,
        height: usize,
        t: &FooterTheme,
        block: &BlockTheme,
        p: &MiniPermission,
        directory: Option<&str>,
        mono: bool,
    ) -> Option<(usize, usize)> {
        let compact = Self::compact(width, height);
        let d = Dock {
            t,
            width,
            bottom: y + height,
            compact,
            mono,
            busy: self.state.submitting,
            stage: self.state.stage,
        };
        buf.fill_rect(0, y as i32, width as i32, height as i32, t.surface);
        let row = draw_header(buf, &d, y);
        if d.stage == Stage::Reject {
            return self.draw_reject_dock(buf, &d);
        }
        let ctop = self.draw_controls(buf, &d, p);
        // Body scroll box.
        let (mpl, mpr, mpb) = if compact { (0, 0, 0) } else { (1, 3, 1) };
        let vpl = if compact { 0 } else { 1 };
        let vpr = if mono { 0 } else { 1 };
        let body_top = row;
        let body_h = ctop.saturating_sub(body_top + mpb);
        let body_w = width.saturating_sub(mpl + mpr);
        let content_w = body_w.saturating_sub(vpl + vpr + usize::from(!mono));
        let gapb = if compact { 0 } else { 1 };
        let blocks = if d.stage == Stage::Permission {
            permission_blocks(&d, block, p, directory, content_w)
        } else {
            permission_always_lines(&p.request.action, p.request.save.as_deref().unwrap_or(&[]))
                .into_iter()
                .map(|line| Block {
                    x: 0,
                    rows: text_rows(&line, t.text, content_w, WrapMode::Word),
                    buf: None,
                })
                .collect()
        };
        let scrollbar = (!mono).then_some((t.surface, t.line, true));
        scroll_view(
            buf,
            mpl,
            body_top,
            body_w,
            body_h,
            &blocks,
            gapb,
            self.scroll,
            scrollbar,
            vpl,
            vpr,
        );
        let _ = locale::width;
        None
    }

    /// The reject field docked at the bottom with its hints; returns the cursor unless submitting.
    fn draw_reject_dock(&self, buf: &mut Buffer, d: &Dock) -> Option<(usize, usize)> {
        let (t, width, compact, busy) = (d.t, d.width, d.compact, d.busy);
        let mut cursor = None;
        // Reject field docked at the bottom.
        let wide = width >= 80;
        let (bpl, bpr, bpt) = if compact { (0, 0, 0) } else { (2, 3, 1) };
        let inner = width.saturating_sub(bpl + bpr);
        let hint_w = if busy {
            0
        } else {
            sw(if compact {
                "enter reject"
            } else {
                "enter confirm"
            }) + if compact { 1 } else { 2 }
                + sw(if compact { "esc back" } else { "esc cancel" })
        };
        let field_w = if wide {
            inner.saturating_sub(hint_w + if compact { 0 } else { 1 })
        } else {
            inner
        };
        let field_rows = self.reject.rows(field_w, t.formfield_focused_text);
        let placeholder_rows = text_rows(
            "Tell OpenCode what to do differently",
            t.muted,
            field_w,
            WrapMode::Word,
        );
        let fh = if self.reject.plain_text().is_empty() {
            placeholder_rows.len()
        } else {
            field_rows.len()
        }
        .clamp(1, 3);
        let box_h = if wide {
            fh
        } else {
            fh + if compact { 0 } else { 1 } + 1
        } + bpt * 2;
        let top = d.bottom.saturating_sub(box_h);
        buf.fill_rect(0, top as i32, width as i32, box_h as i32, t.line);
        let fy = top + bpt;
        buf.fill_rect(
            bpl as i32,
            fy as i32,
            field_w as i32,
            fh as i32,
            t.formfield_focused_bg,
        );
        if self.reject.plain_text().is_empty() {
            for (i, r) in placeholder_rows.iter().take(fh).enumerate() {
                let r: Vec<StyledChunk> = r
                    .iter()
                    .map(|c| StyledChunk {
                        bg: t.formfield_focused_bg,
                        ..c.clone()
                    })
                    .collect();
                buf.draw_chunks(bpl as i32, (fy + i) as i32, &r, field_w);
            }
        } else {
            for (i, r) in field_rows.iter().take(fh).enumerate() {
                buf.draw_chunks(bpl as i32, (fy + i) as i32, &r.chunks, field_w);
            }
        }
        let (cr, cc) = self.reject.visual_cursor(field_w);
        if !busy {
            cursor = Some((bpl + cc, fy + cr.min(fh - 1)));
        }
        let hy = if wide {
            fy
        } else {
            fy + fh + if compact { 0 } else { 1 }
        };
        let hx = if wide {
            width.saturating_sub(bpr + hint_w.max(if busy { 1 } else { 0 }))
        } else {
            bpl
        };
        if busy {
            let msg = if compact {
                "Waiting…"
            } else {
                "Waiting for permission event…"
            };
            let x = if wide {
                width.saturating_sub(bpr + sw(msg))
            } else {
                bpl
            };
            buf.draw_chunks(
                x as i32,
                hy as i32,
                &[StyledChunk::plain(msg, t.running)],
                inner,
            );
        } else {
            let a = vec![
                StyledChunk::plain("enter ", t.text),
                StyledChunk::plain(if compact { "reject" } else { "confirm" }, t.muted),
            ];
            let b = vec![
                StyledChunk::plain("esc ", t.text),
                StyledChunk::plain(if compact { "back" } else { "cancel" }, t.muted),
            ];
            let aw: usize = a.iter().map(|c| sw(&c.text)).sum();
            buf.draw_chunks(hx as i32, hy as i32, &a, inner);
            buf.draw_chunks(
                (hx + aw + if compact { 1 } else { 2 }) as i32,
                hy as i32,
                &b,
                inner,
            );
        }
        cursor
    }

    /// The option buttons and hints at the bottom; returns the controls' top row.
    fn draw_controls(&self, buf: &mut Buffer, d: &Dock, p: &MiniPermission) -> usize {
        let (t, width, compact, mono) = (d.t, d.width, d.compact, d.mono);
        let opts = self.options(p);
        let controls_w = opts
            .iter()
            .map(|o| sw(permission_label(*o)) + 3)
            .sum::<usize>()
            .saturating_sub(1);
        let hint = if compact && width < 56 {
            "pgup/pgdn scroll".to_string()
        } else {
            format!(
                "{} select  enter confirm  esc {}",
                if mono { "left/right" } else { "⇆" },
                if d.stage == Stage::Always {
                    "cancel"
                } else {
                    "reject"
                }
            )
        };
        let inline = controls_w + sw(&hint) < width.saturating_sub(if compact { 0 } else { 5 });
        let (cpl, cpr, cpt) = if compact { (0, 0, 0) } else { (2, 3, 1) };
        let inner = width.saturating_sub(cpl + cpr);
        // Buttons wrap within their box.
        let button_rows = button_rows(&opts, if inline { controls_w } else { inner });
        let ctrl_h = if inline {
            button_rows.len()
        } else {
            button_rows.len() + if compact { 0 } else { 1 } + 1
        } + cpt * 2;
        let ctop = d.bottom.saturating_sub(ctrl_h);
        buf.fill_rect(0, ctop as i32, width as i32, ctrl_h as i32, t.pane);
        let by = ctop + cpt;
        self.draw_buttons(buf, d, &button_rows, cpl, by);
        let hy = if inline {
            by
        } else {
            by + button_rows.len() + if compact { 0 } else { 1 }
        };
        draw_control_hints(buf, d, inline, hy, inner);
        ctop
    }

    fn draw_buttons(
        &self,
        buf: &mut Buffer,
        d: &Dock,
        button_rows: &[Vec<(PermOption, usize)>],
        cpl: usize,
        by: usize,
    ) {
        let t = d.t;
        for (r, rowv) in button_rows.iter().enumerate() {
            for (o, bx) in rowv {
                let selected = *o == self.state.selected;
                let label = permission_label(*o);
                let bg = if selected {
                    t.action_focused_bg
                } else {
                    Color::TRANSPARENT
                };
                buf.fill_rect(
                    (cpl + bx) as i32,
                    (by + r) as i32,
                    (sw(label) + 2) as i32,
                    1,
                    if selected {
                        t.action_focused_bg
                    } else {
                        t.pane
                    },
                );
                buf.draw_chunks(
                    (cpl + bx + 1) as i32,
                    (by + r) as i32,
                    &[StyledChunk {
                        text: label.into(),
                        fg: if selected {
                            t.action_focused_text
                        } else {
                            t.action_secondary_text
                        },
                        bg,
                        attrs: if selected && d.mono { attr::INVERSE } else { 0 },
                    }],
                    sw(label),
                );
            }
        }
    }
}

/// The title row and, while rejecting in full size, the instruction under it; returns the body's top row.
fn draw_header(buf: &mut Buffer, d: &Dock, y: usize) -> usize {
    let (t, width, compact, stage) = (d.t, d.width, d.compact, d.stage);
    let (pl, pr, pt, gap) = if compact { (0, 0, 0, 0) } else { (2, 3, 1, 1) };
    let mut row = y + pt;
    let title = match stage {
        Stage::Always => "Always allow",
        Stage::Reject => {
            if width < 24 {
                "Reject"
            } else {
                "Reject permission"
            }
        }
        Stage::Permission => {
            if width < 24 {
                "Permission"
            } else {
                "Permission required"
            }
        }
    };
    let hw = width.saturating_sub(pl + pr);
    let head = layout(
        &[
            StyledChunk::plain(if d.mono { "! " } else { "△ " }, t.permission),
            StyledChunk::plain(title, t.text),
        ],
        hw.max(1),
        WrapMode::None,
        true,
    );
    if let Some(l) = head.first() {
        buf.draw_chunks(pl as i32, row as i32, &l.chunks, hw);
    }
    row += 1;
    if !compact && stage == Stage::Reject {
        row += gap;
        buf.draw_chunks(
            pl as i32,
            row as i32,
            &[StyledChunk::plain(
                "Tell OpenCode what to do differently",
                t.muted,
            )],
            hw,
        );
        row += 1;
    }
    row += if compact { 0 } else { 1 };
    row
}

/// Lay the option buttons out in rows of width `bw`: each entry is the option and its column.
fn button_rows(opts: &[PermOption], bw: usize) -> Vec<Vec<(PermOption, usize)>> {
    let mut button_rows: Vec<Vec<(PermOption, usize)>> = vec![vec![]];
    let mut x = 0;
    for o in opts {
        let w = sw(permission_label(*o)) + 2;
        if x > 0 && x + w > bw {
            button_rows.push(vec![]);
            x = 0;
        }
        button_rows
            .last_mut()
            .expect("button_rows always holds at least one row")
            .push((*o, x));
        x += w + 1;
    }
    button_rows
}

/// The key hints (or the waiting notice) beside or under the buttons.
fn draw_control_hints(buf: &mut Buffer, d: &Dock, inline: bool, hy: usize, inner: usize) {
    let (t, width, compact, mono) = (d.t, d.width, d.compact, d.mono);
    let (cpl, cpr) = if compact { (0, 0) } else { (2, 3) };
    if d.busy {
        let msg = if compact {
            "Waiting…"
        } else {
            "Waiting for permission event…"
        };
        let hx = if inline {
            width.saturating_sub(cpr + sw(msg))
        } else {
            cpl
        };
        buf.draw_chunks(
            hx as i32,
            hy as i32,
            &[StyledChunk::plain(msg, t.running)],
            inner,
        );
    } else {
        let chunks = if compact && width < 56 {
            vec![
                StyledChunk::plain("pgup/pgdn", t.text),
                StyledChunk::plain(" scroll", t.muted),
            ]
        } else {
            vec![
                StyledChunk::plain(if mono { "left/right" } else { "⇆" }, t.text),
                StyledChunk::plain(" select  ", t.muted),
                StyledChunk::plain("enter", t.text),
                StyledChunk::plain(" confirm  ", t.muted),
                StyledChunk::plain("esc", t.text),
                StyledChunk::plain(
                    format!(
                        " {}",
                        if d.stage == Stage::Always {
                            "cancel"
                        } else {
                            "reject"
                        }
                    ),
                    t.muted,
                ),
            ]
        };
        let w: usize = chunks.iter().map(|c| sw(&c.text)).sum();
        let hx = if inline {
            width.saturating_sub(cpr + w)
        } else {
            cpl
        };
        buf.draw_chunks(hx as i32, hy as i32, &chunks, inner);
    }
}

/// The permission stage's body: the info row, then the diff, patch, or detail lines.
fn permission_blocks(
    d: &Dock,
    block: &BlockTheme,
    p: &MiniPermission,
    directory: Option<&str>,
    content_w: usize,
) -> Vec<Block> {
    let (t, compact) = (d.t, d.compact);
    let mut blocks = Vec::new();
    let info = permission_info(p, directory, d.mono);
    let il = if compact { 0 } else { 1 };
    blocks.push(Block {
        x: il,
        rows: chunk_rows(
            &[
                StyledChunk::plain(format!("{} ", info.icon), t.muted),
                StyledChunk::plain(info.title.clone(), t.text),
            ],
            content_w.saturating_sub(il),
            WrapMode::Word,
        ),
        buf: None,
    });
    if let Some(diff) = &info.diff {
        if d.width >= 40 {
            blocks.push(Block {
                x: 0,
                rows: vec![],
                buf: Some(structured::patch_diff_dock(
                    diff,
                    content_w.max(1),
                    block,
                    t.text,
                )),
            });
        } else {
            blocks.push(Block {
                x: 0,
                rows: text_rows(diff, t.text, content_w, WrapMode::Word),
                buf: None,
            });
        }
    } else if let Some(patch) = &info.patch {
        blocks.push(Block {
            x: 0,
            rows: text_rows(patch, t.muted, content_w, WrapMode::Word),
            buf: None,
        });
    } else {
        for line in &info.lines {
            blocks.push(Block {
                x: 0,
                rows: text_rows(line, t.text, content_w, WrapMode::Word),
                buf: None,
            });
        }
    }
    if info.diff.is_none() && info.patch.is_none() && info.lines.is_empty() {
        blocks.push(Block {
            x: 0,
            rows: text_rows("No diff provided", t.muted, content_w, WrapMode::Word),
            buf: None,
        });
    }
    // The inner box groups the info row and content with `gap`; "No diff" sits after it.
    blocks
}

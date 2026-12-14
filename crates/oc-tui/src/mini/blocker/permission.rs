//! The permission blocker body (`footer.permission.tsx`): options, keys, and rendering.

use super::{Block, chunk_rows, scroll_view, text_rows};
use crate::keymap::Stroke;
use crate::mini::cell::{Buffer, Color, StyledChunk, attr};
use crate::mini::permission_shared::{
    PermOption, PermissionBodyState, PermissionReply, Stage, create_permission_body_state,
    permission_always_lines, permission_cancel, permission_escape, permission_info,
    permission_label, permission_options, permission_reject, permission_run, permission_shift,
};
use crate::mini::structured;
use crate::mini::text::{WrapMode, layout};
use crate::mini::textarea::TextArea;
use crate::mini::theme::{BlockTheme, FooterTheme};
use crate::mini::types::MiniPermission;
use crate::util::locale::{self, width as sw};

pub struct PermissionBody {
    state: PermissionBodyState,
    scroll: usize,
    reject: TextArea,
}

impl PermissionBody {
    pub fn new(p: &MiniPermission) -> PermissionBody {
        PermissionBody {
            state: create_permission_body_state(&p.request.id, &p.request.session_id),
            scroll: 0,
            reject: TextArea::new(),
        }
    }

    pub fn request_id(&self) -> &str {
        &self.state.request_id
    }

    fn options(&self, p: &MiniPermission) -> Vec<PermOption> {
        permission_options(self.state.stage)
            .into_iter()
            .filter(|o| {
                *o != PermOption::Always || p.request.save.as_ref().is_some_and(|s| !s.is_empty())
            })
            .collect()
    }

    fn compact(width: usize, height: usize) -> bool {
        width < 56 || height < 12
    }

    /// Keyboard handling; a reply to send when the user confirmed.
    pub fn key(
        &mut self,
        s: &Stroke,
        p: &MiniPermission,
        _directory: Option<&str>,
        _mono: bool,
        _width: usize,
        _height: usize,
    ) -> Option<PermissionReply> {
        let name = s.name.as_str();
        if self.state.stage == Stage::Reject {
            if name == "escape" {
                self.state = permission_cancel(&self.state);
                return None;
            }
            if name == "return" && !s.shift && !s.meta && !s.ctrl {
                if let Some(r) = permission_reject(&self.state, &p.request.id) {
                    self.state.submitting = true;
                    return Some(r);
                }
                return None;
            }
            if self.state.submitting {
                return None;
            }
            let before = self.reject.plain_text().to_string();
            if let Some(c) = s.is_char() {
                self.reject.insert_text(&c.to_string());
            } else {
                match name {
                    "backspace" => self.reject.delete_char_backward(),
                    "delete" => self.reject.delete_char(),
                    "left" => self.reject.move_left(),
                    "right" => self.reject.move_right(),
                    "home" => self.reject.line_home(),
                    "end" => self.reject.line_end(),
                    _ if s.ctrl && name == "a" => self.reject.line_home(),
                    _ if s.ctrl && name == "e" => self.reject.line_end(),
                    _ if s.ctrl && name == "w" => self.reject.delete_word_backward(),
                    _ if s.ctrl && name == "u" => self.reject.delete_to_line_start(),
                    _ if s.ctrl && name == "k" => self.reject.delete_to_line_end(),
                    _ if name == "return" || (s.ctrl && name == "j") => self.reject.newline(),
                    _ => {}
                }
            }
            if self.reject.plain_text() != before {
                self.state.message = self.reject.plain_text().to_string();
            }
            return None;
        }
        if name == "pageup" || name == "pagedown" {
            if name == "pageup" {
                self.scroll = self.scroll.saturating_sub(4);
            } else {
                self.scroll += 4;
            }
            return None;
        }
        if self.state.submitting {
            return None;
        }
        let opts = self.options(p);
        match name {
            "tab" => {
                self.state = permission_shift(&self.state, if s.shift { -1 } else { 1 }, &opts)
            }
            "left" | "h" => self.state = permission_shift(&self.state, -1, &opts),
            "right" | "l" => self.state = permission_shift(&self.state, 1, &opts),
            "return" => {
                let step = permission_run(&self.state, &p.request.id, self.state.selected);
                self.state = step.state;
                if step.reply.is_some() {
                    self.state.submitting = true;
                }
                if self.state.stage == Stage::Reject {
                    self.reject.set_text(&self.state.message);
                }
                return step.reply;
            }
            "escape" => {
                self.state = permission_escape(&self.state);
                if self.state.stage == Stage::Reject {
                    self.reject.set_text(&self.state.message);
                }
            }
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if self.state.stage == Stage::Reject {
            self.reject.insert_text(text);
            self.state.message = self.reject.plain_text().to_string();
        }
    }

    pub fn reply_failed(&mut self) {
        self.state.submitting = false;
    }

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
        let stage = self.state.stage;
        let busy = self.state.submitting;
        buf.fill_rect(0, y as i32, width as i32, height as i32, t.surface);
        let bottom = y + height;
        // Header.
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
                StyledChunk::plain(if mono { "! " } else { "△ " }, t.permission),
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
        let mut cursor = None;
        if stage == Stage::Reject {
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
            let top = bottom.saturating_sub(box_h);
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
            return cursor;
        }
        // Controls at the bottom.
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
                if stage == Stage::Always {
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
        let mut button_rows: Vec<Vec<(PermOption, usize)>> = vec![vec![]];
        let bw = if inline { controls_w } else { inner };
        let mut x = 0;
        for o in &opts {
            let w = sw(permission_label(*o)) + 2;
            if x > 0 && x + w > bw {
                button_rows.push(vec![]);
                x = 0;
            }
            button_rows.last_mut().unwrap().push((*o, x));
            x += w + 1;
        }
        let ctrl_h = if inline {
            button_rows.len()
        } else {
            button_rows.len() + if compact { 0 } else { 1 } + 1
        } + cpt * 2;
        let ctop = bottom.saturating_sub(ctrl_h);
        buf.fill_rect(0, ctop as i32, width as i32, ctrl_h as i32, t.pane);
        let by = ctop + cpt;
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
                        attrs: if selected && mono { attr::INVERSE } else { 0 },
                    }],
                    sw(label),
                );
            }
        }
        let hy = if inline {
            by
        } else {
            by + button_rows.len() + if compact { 0 } else { 1 }
        };
        if busy {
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
                            if stage == Stage::Always {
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
        // Body scroll box.
        let (mpl, mpr, mpb) = if compact { (0, 0, 0) } else { (1, 3, 1) };
        let vpl = if compact { 0 } else { 1 };
        let vpr = if mono { 0 } else { 1 };
        let body_top = row;
        let body_h = ctop.saturating_sub(body_top + mpb);
        let body_w = width.saturating_sub(mpl + mpr);
        let content_w = body_w.saturating_sub(vpl + vpr + usize::from(!mono));
        let gapb = if compact { 0 } else { 1 };
        let mut blocks = Vec::new();
        if stage == Stage::Permission {
            let info = permission_info(p, directory, mono);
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
                if width >= 40 {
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
        } else {
            for line in
                permission_always_lines(&p.request.action, p.request.save.as_deref().unwrap_or(&[]))
            {
                blocks.push(Block {
                    x: 0,
                    rows: text_rows(&line, t.text, content_w, WrapMode::Word),
                    buf: None,
                });
            }
        }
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
}

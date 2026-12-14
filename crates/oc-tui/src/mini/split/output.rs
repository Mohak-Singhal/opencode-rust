//! Writing a frame: transitions, appended scrollback commits, the footer paint, and cursor placement.

use super::ansi::{move_to_output_cursor, write_cells, write_cells_with};
use super::images::blocks_fallback;
use super::{CursorReq, Split, TransitionMode};
use crate::mini::cell::Buffer;
use crate::mini::scrollback::{Commit, row_widths};
use std::fmt::Write as _;

impl Split {
    pub(super) fn emit(&mut self, s: &str) {
        self.out.extend_from_slice(s.as_bytes());
    }

    /// `applyPendingSplitFooterTransition`.
    pub(super) fn apply_transition(&mut self, out: &mut String) {
        let Some(t) = self.transition.take() else {
            return;
        };
        if t.source_height == 0 || t.target_height == 0 {
            return;
        }
        match t.mode {
            TransitionMode::ViewportScroll => {
                if t.scroll_lines == 0 {
                    return;
                }
                self.sb.note_viewport_scroll(t.scroll_lines);
                if t.source_top_line < t.target_top_line {
                    let _ = write!(out, "\x1b[{}T", t.scroll_lines);
                } else if t.source_top_line > t.target_top_line {
                    let _ = write!(out, "\x1b[{}S", t.scroll_lines);
                }
            }
            TransitionMode::ClearStaleRows => {
                let source_end = t.source_top_line + t.source_height - 1;
                let target_end = t.target_top_line + t.target_height - 1;
                for line in t.source_top_line..=source_end {
                    if line >= t.target_top_line && line <= target_end {
                        continue;
                    }
                    let _ = write!(out, "\x1b[{line};1H\x1b[2K");
                }
            }
        }
    }

    /// `appendSplitFooterSnapshotCommit`: returns whether the footer must be redrawn.
    pub(super) fn append_commit(&mut self, out: &mut String, c: &Commit) -> bool {
        let pinned = self.pinned();
        let width = self.term_width;
        let previous_surface = self.render_offset;
        let previous_output = self.sb.render_offset(previous_surface);
        let previous_column = self.sb.tail_column;
        let snap = &c.buf;
        let has_content = snap.width > 0 && snap.height > 0;
        let columns = (c.row_columns as u32).min(snap.width as u32);
        let starts_mid_line = previous_column > 0 && c.start_on_new_line;
        let starts_wrapped_line = previous_column >= width;
        let previous_footer_top = (previous_surface + 1).max(1);
        // `prepareSnapshotImages`: native images, or the text fallback drawn into the snapshot.
        let protocol = crate::graphics::snapshot::prepare(
            &self.caps,
            &c.images,
            columns,
            c.start_on_new_line,
            previous_column,
            pinned,
        );
        let fallback;
        let snap = if protocol.is_none() && !c.images.is_empty() {
            fallback = blocks_fallback(snap, &c.images);
            &fallback
        } else {
            snap
        };
        let history = match protocol {
            Some(crate::graphics::Protocol::Kitty) => match self.kitty_history {
                Some(first) => {
                    self.kitty_history = first.checked_add(c.images.len() as u32);
                    Some(first - 1)
                }
                None => None,
            },
            _ => None,
        };
        let protocol = if protocol == Some(crate::graphics::Protocol::Kitty) && history.is_none() {
            None
        } else {
            protocol
        };
        let widths = row_widths(snap, columns as usize);
        let mut ends_last_row = c.trailing_newline;
        if has_content {
            if starts_mid_line {
                self.sb.note_newline();
            }
            for (row, w) in widths.iter().enumerate() {
                self.sb.publish_row(
                    *w as u32,
                    width,
                    row + 1 < widths.len() || c.trailing_newline,
                );
            }
            self.sb.published_rows = self.sb.published_rows.min(pinned);
            ends_last_row = c.trailing_newline || (pinned == 0 && self.sb.tail_column >= width);
            if pinned == 0 {
                self.sb.tail_column = 0;
            }
        }
        let next_output = self.sb.render_offset(pinned);
        let next_render = self.clamp_surface_offset(previous_surface, pinned);
        let target_footer_top = (next_render + 1).max(1);
        let bounded = has_content && next_render == pinned && next_output == next_render;
        let repaint_footer = bounded && pinned < 2;
        let redraw = previous_surface != next_render || repaint_footer;
        if has_content {
            if target_footer_top > previous_footer_top {
                for line in previous_footer_top..target_footer_top {
                    let _ = write!(out, "\x1b[{line};1H\x1b[2K");
                }
            }
            if bounded {
                let _ = write!(out, "\x1b[1;{}r", pinned.max(2));
            }
            move_to_output_cursor(out, previous_output, previous_column, width);
            if starts_mid_line || starts_wrapped_line {
                out.push_str("\r\n");
            } else if previous_column + widths.first().copied().unwrap_or(0) as u32 > width {
                out.push_str("\x1b[0m\x1bD\x1b[2K\x1b[A");
            }
            // `writeSnapshotCommit`.
            out.push_str("\x1b[0m\x1b[K");
            let kitty = protocol == Some(crate::graphics::Protocol::Kitty);
            let covered = |x: u16, y: u16| {
                kitty
                    && c.images
                        .iter()
                        .any(|i| x >= i.x && x < i.x + i.width && y >= i.y && y < i.y + i.height)
            };
            for y in 0..snap.height {
                write_cells_with(out, snap, y, widths[y as usize], &covered);
                out.push_str("\x1b[0m");
                if let Some(p) = protocol {
                    crate::graphics::snapshot::after_row(
                        out,
                        &self.caps,
                        &c.images,
                        y,
                        p,
                        history.unwrap_or(0),
                    );
                }
                let last = y + 1 >= snap.height;
                if !last || ends_last_row {
                    out.push_str("\r\n\x1b[K");
                }
            }
            if bounded {
                let scroll_back = pinned < 2 && pinned + self.term_height > 1;
                out.push_str(if scroll_back { "\x1bD\x1b[r" } else { "\x1b[r" });
            }
        }
        self.render_offset = next_render;
        if redraw {
            let _ = write!(out, "\x1b[{target_footer_top};1H");
        }
        redraw
    }

    /// Paint the footer at the current offset: changed rows only, or every row when forced. Images placed in the
    /// footer follow its rows: a Kitty image is placed again when it or the footer moved, a Sixel painted again
    /// when a row it covers was written.
    pub(super) fn paint_footer(&mut self, out: &mut String, footer: &Buffer, force: bool) {
        let shown = self.footer_images.layout(
            &self.caps,
            (self.term_width as u16, self.term_height as u16),
        );
        let fallback;
        let footer = if shown.is_empty() {
            footer
        } else {
            fallback = self.footer_images.apply(footer, &shown);
            &fallback
        };
        let top = self.render_offset + 1;
        let mut written = vec![false; footer.height as usize];
        let force = force
            || self.force_full
            || self.current.as_ref().is_none_or(|(t, b)| {
                *t != top || b.width != footer.width || b.height != footer.height
            });
        for y in 0..footer.height.min(self.split_height as u16) {
            if !force
                && let Some((_, prev)) = &self.current
                && (0..footer.width).all(|x| prev.get(x, y) == footer.get(x, y))
            {
                continue;
            }
            let _ = write!(out, "\x1b[{};1H", top + y as u32);
            write_cells(out, footer, y, footer.width as usize);
            out.push_str("\x1b[0m");
            written[y as usize] = true;
        }
        self.current = Some((top, footer.clone()));
        self.force_full = false;
        self.footer_images
            .emit(out, &self.caps, shown, top, &written);
    }

    pub(super) fn place_cursor(&mut self, out: &mut String, cursor: Option<CursorReq>) {
        match cursor {
            Some(c) if (c.y as u32) < self.split_height => {
                // OpenTUI sends the cursor color (OSC 12) and its style (DECSCUSR) together when either changes.
                if self.cursor_style != Some(c.style)
                    || (c.color.is_some() && self.cursor_color != c.color)
                {
                    if let Some((r, g, b)) = c.color {
                        let _ = write!(out, "\x1b]12;#{r:02x}{g:02x}{b:02x}\x07");
                        self.cursor_color = c.color;
                    }
                    let _ = write!(out, "\x1b[{} q", c.style);
                    self.cursor_style = Some(c.style);
                }
                let _ = write!(
                    out,
                    "\x1b[{};{}H\x1b[?25h",
                    self.render_offset + 1 + c.y as u32,
                    c.x as u32 + 1
                );
                self.cursor_visible = true;
            }
            _ => {
                out.push_str("\x1b[?25l");
                self.cursor_visible = false;
            }
        }
    }
}

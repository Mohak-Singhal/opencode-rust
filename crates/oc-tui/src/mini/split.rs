//! The split-footer terminal renderer (OpenTUI 0.7.0 `screenMode: "split-footer"` with
//! `externalOutputMode: "capture-stdout"`): scrollback commits are appended above a footer region
//! that is repainted in place at the bottom of the main screen. Ports `split-scrollback.zig`, the
//! split paths of `renderer.zig` (`appendSplitFooterSnapshotCommit`, `writeSnapshotCommit`, footer
//! transitions) and the split bookkeeping of `renderer.ts` (`applyScreenMode`, `processResize`,
//! `resetSplitFooterForReplay`, pending tail columns).
//!
//! Output is collected in [`Split::out`]; the caller writes it to the terminal.

use super::cell::Buffer;
use super::scrollback::{Commit, tail_after_commit};

mod ansi;
mod images;
mod output;

pub use images::{FooterImage, FooterImages, Shown};

/// `SplitScrollback` (native): rows published above the footer and the output column of the last one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SplitScrollback {
    pub published_rows: u32,
    pub tail_column: u32,
}

impl SplitScrollback {
    pub fn reset(&mut self, seed_rows: u32) {
        self.published_rows = seed_rows;
        self.tail_column = 0;
    }

    pub fn render_offset(&self, surface_offset: u32) -> u32 {
        if surface_offset == 0 {
            0
        } else {
            self.published_rows.min(surface_offset)
        }
    }

    pub fn note_viewport_scroll(&mut self, lines: u32) {
        self.published_rows -= lines.min(self.published_rows);
        if self.published_rows == 0 {
            self.tail_column = 0;
        }
    }

    pub fn note_newline(&mut self) {
        if self.published_rows == 0 {
            self.published_rows = 1;
        }
        self.published_rows += 1;
        self.tail_column = 0;
    }

    pub fn publish_row(&mut self, columns: u32, width: u32, trailing_newline: bool) {
        self.publish_columns(columns, width);
        if trailing_newline {
            self.note_newline();
        }
    }

    fn publish_columns(&mut self, columns: u32, width: u32) {
        if columns == 0 {
            return;
        }
        let width = width.max(1);
        let mut remaining = columns;
        while remaining > 0 {
            if self.published_rows == 0 {
                self.published_rows = 1;
            }
            if self.tail_column >= width {
                self.published_rows += 1;
                self.tail_column = 0;
            }
            let step = remaining.min(width - self.tail_column);
            self.tail_column += step;
            remaining -= step;
            if remaining > 0 && self.tail_column >= width {
                self.published_rows += 1;
                self.tail_column = 0;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionMode {
    ViewportScroll,
    ClearStaleRows,
}

/// `PendingSplitFooterTransition`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub mode: TransitionMode,
    pub source_top_line: u32,
    pub source_height: u32,
    pub target_top_line: u32,
    pub target_height: u32,
    pub scroll_lines: u32,
}

/// What OpenTUI sends when the renderer stops: the default cursor color and style.
pub const CURSOR_RESET: &str = "\x1b]12;default\x07\x1b]112\x07\x1b[0 q";

/// Cursor request for the footer frame (the focused textarea's cursor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorReq {
    pub x: u16,
    pub y: u16,
    /// DECSCUSR style number (1 blinking block, 2 steady block, 5/6 bar ...).
    pub style: u8,
    pub color: Option<(u8, u8, u8)>,
}

pub struct Split {
    pub out: Vec<u8>,
    pub term_width: u32,
    pub term_height: u32,
    /// Requested footer height (`renderer.footerHeight`).
    footer_height: u32,
    /// Effective footer height (`_splitHeight`).
    split_height: u32,
    /// Surface offset: the footer's top line is `render_offset + 1`.
    render_offset: u32,
    sb: SplitScrollback,
    /// TS-side tail column after all completed commits.
    split_tail_column: usize,
    queue: Vec<Commit>,
    transition: Option<Transition>,
    force_full: bool,
    current: Option<(u32, Buffer)>,
    cursor_visible: bool,
    cursor_style: Option<u8>,
    cursor_color: Option<(u8, u8, u8)>,
    /// Terminal graphics capabilities (images in scrollback and the footer).
    pub caps: crate::graphics::Caps,
    /// `kittyHistoryNextImageId`: scrollback images get ids above every live one.
    kitty_history: Option<u32>,
    /// Images placed in the footer: the live frame's state.
    pub footer_images: FooterImages,
}

impl Split {
    /// A split-footer renderer for a `width`×`height` terminal with the cursor on row `cursor_row`
    /// (1-based, from the startup CPR; 0 when the terminal did not answer).
    pub fn new(width: u32, height: u32, footer_height: u32, cursor_row: u32) -> Split {
        let mut s = Split {
            out: Vec::new(),
            term_width: width,
            term_height: height,
            footer_height,
            split_height: footer_height.min(height),
            render_offset: 0,
            sb: SplitScrollback::default(),
            split_tail_column: 0,
            queue: Vec::new(),
            transition: None,
            force_full: true,
            current: None,
            cursor_visible: false,
            cursor_style: None,
            cursor_color: None,
            caps: crate::graphics::Caps::from_env(&|_| None),
            kitty_history: None,
            footer_images: FooterImages::default(),
        };
        let salt = FooterImages::salt();
        s.footer_images.salt = salt;
        s.kitty_history = Some(salt + crate::graphics::kitty::IMAGE_ID_MASK + 1);
        let seed = if cursor_row == 0 {
            0
        } else {
            cursor_row.max(1).min(height.max(1))
        };
        s.reset_scrollback(seed);
        s
    }

    pub fn width(&self) -> usize {
        self.term_width.max(1) as usize
    }

    pub fn footer_height(&self) -> u32 {
        self.footer_height
    }

    pub fn split_height(&self) -> u32 {
        self.split_height
    }

    /// The footer's top line (1-based).
    pub fn footer_top(&self) -> u32 {
        self.render_offset + 1
    }

    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty()
    }

    fn pinned(&self) -> u32 {
        self.term_height.saturating_sub(self.split_height)
    }

    fn reset_scrollback(&mut self, seed_rows: u32) {
        self.sb.reset(seed_rows);
        self.render_offset = self.sb.render_offset(self.pinned());
        self.split_tail_column = 0;
    }

    fn clamp_surface_offset(&self, surface_offset: u32, pinned: u32) -> u32 {
        let output = self.sb.render_offset(pinned);
        surface_offset.clamp(output.min(pinned), pinned)
    }

    fn sync_scrollback(&mut self) {
        self.render_offset = self.clamp_surface_offset(self.render_offset, self.pinned());
    }

    /// `getPendingSplitTailColumn()`.
    pub fn tail_column(&self) -> usize {
        let width = self.width();
        let mut tail = self.split_tail_column;
        for c in &self.queue {
            tail = tail_after_commit(c, tail, width);
        }
        tail
    }

    /// `writeToScrollback` / scrollback surface commit: queue a snapshot.
    pub fn enqueue(&mut self, commit: Commit) {
        self.queue.push(commit);
    }

    /// Render a frame: flush queued commits (each batch repaints the footer after it), then apply
    /// a pending footer transition and paint `footer` with `cursor`.
    pub fn render(&mut self, footer: &Buffer, cursor: Option<CursorReq>) {
        let mut out = String::new();
        out.push_str("\x1b[?2026h\x1b[?25l");
        if !self.queue.is_empty() {
            self.apply_transition(&mut out);
            let queue = std::mem::take(&mut self.queue);
            let mut redraw = false;
            for c in &queue {
                redraw |= self.append_commit(&mut out, c);
            }
            self.paint_footer(&mut out, footer, redraw);
            // `completeNativeSplitCommits`.
            self.sync_scrollback();
            let width = self.width();
            for c in &queue {
                self.split_tail_column = tail_after_commit(c, self.split_tail_column, width);
            }
            self.transition = None;
        } else {
            // `prepareSplitFooterRepaintFrame`.
            let previous = self.render_offset;
            let next = match self.transition {
                Some(t)
                    if t.mode == TransitionMode::ViewportScroll
                        && t.target_top_line > 0
                        && t.scroll_lines > 0 =>
                {
                    t.target_top_line - 1
                }
                _ => self.clamp_surface_offset(previous, self.pinned()),
            };
            self.render_offset = next;
            self.apply_transition(&mut out);
            self.paint_footer(&mut out, footer, previous != next);
        }
        self.place_cursor(&mut out, cursor);
        out.push_str("\x1b[?2026l");
        self.emit(&out);
    }

    /// `renderer.footerHeight = height` (`applyScreenMode("split-footer", ..., height)`). Call
    /// [`Split::render`] first when commits are queued: upstream defers the change until they flush.
    pub fn set_footer_height(&mut self, footer_height: u32) {
        let prev_split = self.split_height;
        let next_split = footer_height.min(self.term_height);
        self.footer_height = footer_height;
        if prev_split == next_split {
            return;
        }
        let previous_top = self.render_offset + 1;
        let source_top = self
            .transition
            .map(|t| t.source_top_line)
            .unwrap_or(previous_top);
        let source_height = self
            .transition
            .map(|t| t.source_height)
            .unwrap_or(prev_split);
        let source_surface = source_top.saturating_sub(1);
        let source_output = self.sb.render_offset(source_surface);
        let next_pinned = self.term_height.saturating_sub(next_split);
        let next_output = self.sb.render_offset(next_pinned);
        let pending = self.transition;
        let pending_return = pending.is_some() && next_split == source_height;
        let viewport_return = pending_return
            && pending
                .is_some_and(|t| t.mode == TransitionMode::ViewportScroll && t.scroll_lines > 0);
        let shrinking = next_split > 0 && next_split < source_height;
        let growing = next_split > source_height && source_height > 0;
        let next_surface = if next_split == 0 {
            0
        } else if viewport_return {
            pending
                .expect("viewport_return implies a pending split")
                .target_top_line
                - 1
        } else if pending_return || (shrinking && source_surface > 0) {
            source_surface
        } else if shrinking {
            next_output
        } else if growing {
            next_output.max(source_surface.min(next_pinned))
        } else {
            next_pinned
        };
        let target_top = next_surface + 1;
        let scroll_lines = if viewport_return {
            pending
                .expect("viewport_return implies a pending split")
                .scroll_lines
        } else if next_split > 0 && !pending_return {
            source_output.saturating_sub(next_output)
        } else {
            0
        };
        let mode = if (!shrinking || viewport_return) && scroll_lines > 0 {
            TransitionMode::ViewportScroll
        } else {
            TransitionMode::ClearStaleRows
        };
        self.split_height = next_split;
        self.render_offset = next_surface;
        self.transition = Some(Transition {
            mode,
            source_top_line: source_top,
            source_height,
            target_top_line: target_top,
            target_height: next_split,
            scroll_lines,
        });
        self.force_full = true;
    }

    /// `processResize(width, height)`. Call [`Split::render`] first when commits are queued.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == self.term_width && height == self.term_height {
            self.force_full = true;
            return;
        }
        let visible_previous = self
            .transition
            .map(|t| t.source_height)
            .unwrap_or(self.split_height);
        let mut clear_start: Option<u32> = None;
        if width < self.term_width && visible_previous > 0 {
            clear_start = Some(
                (self.render_offset + 1)
                    .min(self.term_height.saturating_sub(visible_previous * 2).max(1)),
            );
        }
        if let Some(t) = self.transition {
            clear_start = Some(clear_start.map_or(t.source_top_line, |c| c.min(t.source_top_line)));
        }
        if let Some(line) = clear_start {
            let s = format!("\x1b[{line};1H\x1b[J");
            self.emit(&s);
        }
        self.term_width = width;
        self.term_height = height;
        self.split_height = self.footer_height.min(height);
        self.force_full = true;
        self.transition = None;
        self.sync_scrollback();
    }

    /// `resetSplitFooterForReplay({ clearSavedLines })`. Call [`Split::render`] first when commits
    /// are queued: upstream applies the reset after the commits queued before it.
    pub fn reset_for_replay(&mut self, clear_saved_lines: bool) {
        let s = format!(
            "\x1b[r\x1b[0m\x1b[H\x1b[2J{}\x1b[H",
            if clear_saved_lines { "\x1b[3J" } else { "" }
        );
        self.emit(&s);
        self.transition = None;
        self.reset_scrollback(0);
        self.force_full = true;
    }

    /// Leave split-footer mode (`screenMode = "main-screen"`): clear the footer rows and leave the
    /// cursor on the footer's top line.
    pub fn leave(&mut self) {
        let mut images = String::new();
        self.footer_images.clear(&mut images, &self.caps);
        self.emit(&images);
        let top = self
            .transition
            .map(|t| t.source_top_line)
            .unwrap_or(self.render_offset + 1);
        let s = format!(
            "\x1b[?2026h\x1b[r\x1b[{top};1H\x1b[J\x1b[?25h{CURSOR_RESET}\x1b[?25h\x1b[?2026l"
        );
        self.emit(&s);
    }

    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }
}

#[cfg(test)]
mod tests;

//! Scrollback entries (`src/mini/scrollback.surface.ts`, `scrollback.writer.tsx`, `scrollback.shared.ts`):
//! retained streaming surfaces for assistant/reasoning/tool text, static writers for everything else,
//! separators between entry groups and the turn summary. Output is a sequence of [`Commit`]s for the
//! split-footer renderer.

mod grouping;
mod render;
mod streaming;
mod writers;

use super::cell::Buffer;
use super::marked::ParseState;
use super::theme::RunTheme;
use super::types::*;

pub use grouping::{entry_color, entry_group_key, entry_look, same_entry_group, separator_rows};
pub use render::{
    place, render_entry, row_widths, scrollback_image_size, tail_after_commit, turn_summary,
};

/// One scrollback commit: rows rendered at the terminal width.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub buf: Buffer,
    pub row_columns: usize,
    pub start_on_new_line: bool,
    pub trailing_newline: bool,
    /// Images over cells of `buf` (a scrollback image entry).
    pub images: Vec<crate::graphics::snapshot::SnapImage>,
}

/// Where commits go: the split-footer renderer.
pub trait Sink {
    fn width(&self) -> usize;
    /// `getPendingSplitTailColumn()`: the output column after everything queued so far.
    fn tail_column(&self) -> usize;
    fn commit(&mut self, c: Commit);
    /// Image geometry: the graphics capabilities, the terminal size and the footer's height.
    fn graphics(&self) -> Option<(crate::graphics::Caps, (u16, u16), usize)> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveKind {
    Text,
    Code,
    Markdown,
}

struct Active {
    kind: ActiveKind,
    filetype: Option<String>,
    commit: StreamCommit,
    content: String,
    committed_rows: usize,
    committed_blocks: usize,
    pending_spacer: usize,
    rendered: bool,
    start_on_new_line: bool,
    first_line_offset: usize,
    commits: usize,
    parse: Option<ParseState>,
}

pub struct ScrollbackStream {
    tail: Option<StreamCommit>,
    rendered: Option<StreamCommit>,
    active: Option<Active>,
    pub wrote: bool,
    pub mono: bool,
    pub image_preview: bool,
    pub shell_output: bool,
    pub theme: RunTheme,
    destroyed: bool,
}

impl ScrollbackStream {
    pub fn new(
        theme: RunTheme,
        wrote: bool,
        mono: bool,
        shell_output: bool,
        image_preview: bool,
    ) -> Self {
        ScrollbackStream {
            tail: None,
            rendered: None,
            active: None,
            wrote,
            mono,
            image_preview,
            shell_output,
            theme,
            destroyed: false,
        }
    }

    pub fn destroy(&mut self) {
        self.destroyed = true;
        self.active = None;
    }

    pub fn set_theme(&mut self, theme: RunTheme) {
        self.theme = theme;
    }

    fn mark_rendered(&mut self, c: Option<StreamCommit>) {
        if let Some(c) = c {
            self.rendered = Some(c);
        }
    }

    fn write_spacer(&mut self, sink: &mut dyn Sink, rows: usize) {
        if rows == 0 {
            return;
        }
        let w = sink.width().max(1);
        sink.commit(Commit {
            buf: Buffer::new(w as u16, 1),
            row_columns: w,
            start_on_new_line: true,
            trailing_newline: true,
            images: vec![],
        });
        self.wrote = false;
    }
}

#[cfg(test)]
#[path = "scrollback_golden.rs"]
mod golden;

#[cfg(test)]
#[path = "scrollback_image_tests.rs"]
mod image_tests;

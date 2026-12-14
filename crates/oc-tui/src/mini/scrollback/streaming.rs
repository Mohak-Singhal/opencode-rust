//! Streaming surfaces: creating, rendering, flushing and finishing the active entry.

use super::grouping::{entry_color, entry_look, same_entry_group, separator_rows, syntax_of};
use super::render::text_rows;
use super::{Active, ActiveKind, Commit, ScrollbackStream, Sink};
use crate::mini::cell::Buffer;
use crate::mini::entry_body::entry_flags;
use crate::mini::markdown::{self, MdStyle, Rendered};
use crate::mini::tool::EntryBody;
use crate::mini::types::*;

impl ScrollbackStream {
    fn create_entry(&self, sink: &dyn Sink, commit: &StreamCommit, body: &EntryBody) -> Active {
        let flags = entry_flags(commit);
        let tail = sink.tail_column();
        let width = sink.width();
        let first_line_offset = if !flags.start_on_new_line && tail > 0 && tail < width {
            tail
        } else {
            0
        };
        let (kind, filetype) = match body {
            EntryBody::Text(_) => (ActiveKind::Text, None),
            EntryBody::Code { filetype, .. } => (ActiveKind::Code, filetype.clone()),
            _ => (ActiveKind::Markdown, None),
        };
        let rows = separator_rows(self.rendered.as_ref(), commit, body);
        Active {
            kind,
            filetype,
            commit: commit.clone(),
            content: String::new(),
            committed_rows: 0,
            committed_blocks: 0,
            pending_spacer: if rows > 0 {
                rows
            } else if self.rendered.is_none() && self.wrote {
                1
            } else {
                0
            },
            rendered: false,
            start_on_new_line: flags.start_on_new_line,
            first_line_offset,
            commits: 0,
            parse: None,
        }
    }

    fn surface(&self, a: &mut Active, width: usize, done: bool) -> (Buffer, Option<Rendered>) {
        let syntax = syntax_of(&self.theme);
        match a.kind {
            ActiveKind::Text => {
                let (fg, attrs) = entry_look(&a.commit, &self.theme.entry);
                (
                    text_rows(&a.content, fg, attrs, width, a.first_line_offset),
                    None,
                )
            }
            ActiveKind::Code => {
                let st = MdStyle {
                    syntax: &syntax,
                    fg: entry_color(&a.commit, &self.theme),
                    mono: self.mono,
                };
                (
                    markdown::code_block(&a.content, a.filetype.as_deref(), width, &st, true),
                    None,
                )
            }
            ActiveKind::Markdown => {
                let st = MdStyle {
                    syntax: &syntax,
                    fg: entry_color(&a.commit, &self.theme),
                    mono: self.mono,
                };
                let state = crate::mini::marked::parse_incremental(&a.content, a.parse.as_ref(), 2);
                let state = if done {
                    crate::mini::marked::parse_incremental(&a.content, Some(&state), 0)
                } else {
                    state
                };
                let r = markdown::render_state(&state, width, &st);
                a.parse = Some(state);
                (r.compose(width as u16), Some(r))
            }
        }
    }

    fn commit_rows(
        sink: &mut dyn Sink,
        a: &mut Active,
        buf: &Buffer,
        start: usize,
        end: usize,
        trailing: bool,
    ) {
        if start == end {
            return;
        }
        let w = buf.width;
        let mut out = Buffer::new(w, (end - start) as u16);
        for y in start..end {
            for x in 0..w as usize {
                let i = (y - start) * w as usize + x;
                out.cells[i] = buf.cells[y * w as usize + x].clone();
            }
        }
        sink.commit(Commit {
            buf: out,
            row_columns: w as usize,
            start_on_new_line: a.commits == 0 && a.start_on_new_line,
            trailing_newline: trailing,
            images: vec![],
        });
        a.commits += 1;
    }

    /// `flushActive(done, trailingNewline)`.
    fn flush_active(&mut self, sink: &mut dyn Sink, done: bool, trailing: bool) -> bool {
        let Some(mut a) = self.active.take() else {
            return false;
        };
        let width = sink.width().max(1);
        let (buf, rendered) = self.surface(&mut a, width, done);
        let result = match rendered {
            None => {
                let height = buf.height as usize;
                let target = if done {
                    height
                } else {
                    a.committed_rows.max(height.saturating_sub(1))
                };
                if target <= a.committed_rows {
                    false
                } else {
                    let spacer = std::mem::take(&mut a.pending_spacer);
                    self.write_spacer(sink, spacer);
                    let t = if done && target == height {
                        trailing
                    } else {
                        false
                    };
                    let from = a.committed_rows;
                    Self::commit_rows(sink, &mut a, &buf, from, target, t);
                    a.committed_rows = target;
                    a.rendered = true;
                    true
                }
            }
            Some(r) => {
                let target = if done {
                    r.blocks.len()
                } else {
                    r.stable.min(r.blocks.len())
                };
                if target <= a.committed_blocks || r.blocks.is_empty() {
                    false
                } else {
                    let ys = r.ys();
                    let start = ys[a.committed_blocks];
                    let end = if target < r.blocks.len() {
                        ys[target]
                    } else {
                        ys[target - 1] + r.blocks[target - 1].buf.height as usize
                    };
                    let t = if done && target == r.blocks.len() {
                        trailing
                    } else {
                        false
                    };
                    let spacer = std::mem::take(&mut a.pending_spacer);
                    self.write_spacer(sink, spacer);
                    Self::commit_rows(sink, &mut a, &buf, start, end, t);
                    a.committed_blocks = target;
                    a.rendered = true;
                    true
                }
            }
        };
        self.active = Some(a);
        result
    }

    /// `finishActive(trailingNewline)`.
    pub(super) fn finish_active(
        &mut self,
        sink: &mut dyn Sink,
        trailing: bool,
    ) -> Option<StreamCommit> {
        self.active.as_ref()?;
        self.flush_active(sink, true, trailing);
        let a = self.active.take()?;
        if a.rendered { Some(a.commit) } else { None }
    }

    pub(super) fn write_streaming(
        &mut self,
        sink: &mut dyn Sink,
        commit: &StreamCommit,
        body: &EntryBody,
    ) {
        let kind = match body {
            EntryBody::Text(_) => ActiveKind::Text,
            EntryBody::Code { .. } => ActiveKind::Code,
            _ => ActiveKind::Markdown,
        };
        let reuse = self
            .active
            .as_ref()
            .is_some_and(|a| same_entry_group(Some(&a.commit), commit) && a.kind == kind);
        if !reuse {
            let done = self.finish_active(sink, false);
            self.mark_rendered(done);
            self.active = Some(self.create_entry(sink, commit, body));
        }
        let add = match body {
            EntryBody::Text(t) | EntryBody::Markdown(t) => t.clone(),
            EntryBody::Code { content, .. } => content.clone(),
            _ => String::new(),
        };
        if let Some(a) = self.active.as_mut() {
            a.commit = commit.clone();
            a.content.push_str(&add);
        }
        self.flush_active(sink, false, false);
        if self.active.as_ref().is_some_and(|a| a.rendered) {
            let c = self.active.as_ref().map(|a| a.commit.clone());
            self.mark_rendered(c);
        }
    }
}

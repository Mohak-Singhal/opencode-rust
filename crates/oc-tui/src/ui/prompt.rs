//! Prompt editor model: multiline textarea with atomic chips (extmarks), undo/redo, history
//! restore, paste collapsing and conversion to the API prompt payload (spec §4).

mod edit;
mod layout;
mod motion;
mod payload;

use super::text::{Seg, Wrap, wrap};
use ratatui::style::Style;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipKind {
    File,
    Agent,
    Skill,
    Paste,
}

/// A chip covering `start..end` (byte offsets) of the text; atomic for the cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    pub start: usize,
    pub end: usize,
    pub kind: ChipKind,
    /// Payload: file attachment / agent / skill object, or the pasted full text.
    pub data: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    text: String,
    cursor: usize,
    chips: Vec<Chip>,
}

#[derive(Clone, Debug, Default)]
pub struct Editor {
    pub text: String,
    pub cursor: usize,
    pub chips: Vec<Chip>,
    pub shell: bool,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// Preferred visual column for up/down.
    goal: Option<usize>,
}

fn prev_boundary(s: &str, i: usize) -> usize {
    let mut j = i.saturating_sub(1);
    while j > 0 && !s.is_char_boundary(j) {
        j -= 1;
    }
    // Step over a whole grapheme.
    let gs: Vec<(usize, &str)> =
        unicode_segmentation::UnicodeSegmentation::grapheme_indices(s, true).collect();
    gs.iter()
        .rev()
        .find(|(o, _)| *o < i)
        .map(|(o, _)| *o)
        .unwrap_or(j)
}

fn next_boundary(s: &str, i: usize) -> usize {
    let gs: Vec<(usize, &str)> =
        unicode_segmentation::UnicodeSegmentation::grapheme_indices(s, true).collect();
    gs.iter()
        .find(|(o, _)| *o >= i)
        .map(|(o, g)| o + g.len())
        .unwrap_or(s.len())
}

impl Editor {
    pub fn new() -> Editor {
        Editor::default()
    }

    fn snapshot(&mut self) {
        self.undo.push(Snapshot {
            text: self.text.clone(),
            cursor: self.cursor,
            chips: self.chips.clone(),
        });
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self) {
        if let Some(s) = self.undo.pop() {
            self.redo.push(Snapshot {
                text: self.text.clone(),
                cursor: self.cursor,
                chips: self.chips.clone(),
            });
            self.text = s.text;
            self.cursor = s.cursor;
            self.chips = s.chips;
        }
    }

    pub fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            self.undo.push(Snapshot {
                text: self.text.clone(),
                cursor: self.cursor,
                chips: self.chips.clone(),
            });
            self.text = s.text;
            self.cursor = s.cursor;
            self.chips = s.chips;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        if !self.text.is_empty() {
            self.snapshot();
        }
        self.text.clear();
        self.cursor = 0;
        self.chips.clear();
        self.goal = None;
    }

    fn chip_at(&self, pos: usize) -> Option<&Chip> {
        self.chips.iter().find(|c| pos > c.start && pos < c.end)
    }

    /// Shift chips after an edit at `at` of `delta` bytes; drop chips overlapping removed ranges.
    fn shift(&mut self, at: usize, removed: usize, inserted: usize) {
        let end = at + removed;
        self.chips
            .retain(|c| !(removed > 0 && c.start < end && c.end > at));
        for c in self.chips.iter_mut() {
            if c.start >= end {
                c.start = c.start - removed + inserted;
                c.end = c.end - removed + inserted;
            }
        }
    }
}

/// Wrap helper for placeholder lines.
pub fn placeholder_lines(text: &str, w: usize, style: Style) -> Vec<Vec<Seg>> {
    wrap(&[Seg::new(text, style)], w, Wrap::Word)
}

#[cfg(test)]
mod tests;

//! Text editing: insert, chips, range replacement, deletion and paste handling.

use super::{Chip, ChipKind, Editor, next_boundary, prev_boundary};
use serde_json::{Value, json};

impl Editor {
    pub fn insert(&mut self, s: &str) {
        self.snapshot();
        self.insert_raw(s);
    }

    fn insert_raw(&mut self, s: &str) {
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.end;
        }
        let at = self.cursor;
        self.text.insert_str(at, s);
        self.shift(at, 0, s.len());
        self.cursor = at + s.len();
        self.goal = None;
    }

    /// Insert a chip with its text at the cursor plus one trailing space.
    pub fn insert_chip(&mut self, text: &str, kind: ChipKind, data: Value, trailing_space: bool) {
        self.snapshot();
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.end;
        }
        let at = self.cursor;
        self.insert_raw(text);
        self.chips.push(Chip {
            start: at,
            end: at + text.len(),
            kind,
            data,
        });
        self.chips.sort_by_key(|c| c.start);
        if trailing_space && !self.text[self.cursor..].starts_with(' ') {
            self.insert_raw(" ");
        }
    }

    /// Replace `start..end` (bytes) with `text`.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) {
        self.snapshot();
        let end = end.min(self.text.len());
        let start = start.min(end);
        self.text.replace_range(start..end, text);
        self.shift(start, end - start, text.len());
        self.cursor = start + text.len();
    }

    pub fn delete_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        // Expand to include chips partially covered.
        let mut s = start;
        let mut e = end;
        for c in &self.chips {
            if c.start < e && c.end > s {
                s = s.min(c.start);
                e = e.max(c.end);
            }
        }
        self.snapshot();
        self.text.replace_range(s..e, "");
        self.shift(s, e - s, 0);
        self.cursor = s;
        self.goal = None;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some(c) = self.chips.iter().find(|c| c.end == self.cursor).cloned() {
            self.delete_range(c.start, c.end);
            return;
        }
        let p = prev_boundary(&self.text, self.cursor);
        self.delete_range(p, self.cursor);
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        if let Some(c) = self.chips.iter().find(|c| c.start == self.cursor).cloned() {
            self.delete_range(c.start, c.end);
            return;
        }
        let n = next_boundary(&self.text, self.cursor);
        self.delete_range(self.cursor, n);
    }

    /// Paste a large block as a collapsed chip, or expand an identical adjacent paste chip.
    pub fn paste(&mut self, raw: &str, compact: bool) {
        let text = raw.replace("\r\n", "\n").replace('\r', "\n");
        let trimmed = text.trim();
        let lines = trimmed.matches('\n').count() + 1;
        if compact && (lines >= 3 || trimmed.chars().count() > 150) {
            // Expand an identical paste chip right before the cursor.
            if let Some(c) = self
                .chips
                .iter()
                .find(|c| {
                    c.kind == ChipKind::Paste
                        && (c.end == self.cursor || c.end + 1 == self.cursor)
                        && c.data.get("text").and_then(|t| t.as_str()) == Some(text.as_str())
                })
                .cloned()
            {
                self.chips.retain(|x| *x != c);
                self.replace_range(c.start, c.end, &text);
                return;
            }
            let label = format!("[Pasted ~{lines} lines]");
            self.insert_chip(&label, ChipKind::Paste, json!({ "text": text }), true);
            return;
        }
        self.insert(&text);
    }

    /// Label for the next attachment chip of a kind (`[Image N]`).
    pub fn next_attachment_label(&self, kind: &str) -> String {
        let re = regex::Regex::new(&format!(r"^\[{} (\d+)\]$", regex::escape(kind)))
            .expect("escaped kind makes the pattern valid");
        let max = self
            .chips
            .iter()
            .filter_map(|c| {
                re.captures(&self.text[c.start..c.end])
                    .and_then(|m| m[1].parse::<usize>().ok())
            })
            .max()
            .unwrap_or(0);
        format!("[{kind} {}]", max + 1)
    }

    /// Expand a paste chip containing the cursor (click-to-expand).
    pub fn expand_chip_at_cursor(&mut self) -> bool {
        if let Some(c) = self
            .chips
            .iter()
            .find(|c| {
                c.kind == ChipKind::Paste
                    && self.cursor >= c.start
                    && self.cursor <= c.end
                    && c.data.get("text").is_some()
            })
            .cloned()
        {
            let t = c.data["text"].as_str().unwrap_or("").to_string();
            self.chips.retain(|x| *x != c);
            self.replace_range(c.start, c.end, &t);
            return true;
        }
        false
    }
}

//! Cursor motion by character, word and line, and word/line deletion.

use super::{Editor, next_boundary, prev_boundary};

impl Editor {
    pub fn left(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor = prev_boundary(&self.text, self.cursor);
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.start;
        }
        self.goal = None;
    }

    pub fn right(&mut self) {
        if self.cursor >= self.text.len() {
            return;
        }
        self.cursor = next_boundary(&self.text, self.cursor);
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.end;
        }
        self.goal = None;
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }
    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map(|i| self.cursor + i)
            .unwrap_or(self.text.len())
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
        self.goal = None;
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
        self.goal = None;
    }
    pub fn buffer_home(&mut self) {
        self.cursor = 0;
    }
    pub fn buffer_end(&mut self) {
        self.cursor = self.text.len();
    }

    fn is_word(c: char) -> bool {
        c.is_alphanumeric() || c == '_'
    }

    fn word_left_pos(&self) -> usize {
        let before: Vec<(usize, char)> = self.text[..self.cursor].char_indices().collect();
        let mut i = before.len();
        while i > 0 && !Self::is_word(before[i - 1].1) {
            i -= 1;
        }
        while i > 0 && Self::is_word(before[i - 1].1) {
            i -= 1;
        }
        before
            .get(i)
            .map(|(o, _)| *o)
            .unwrap_or(if i == 0 { 0 } else { self.cursor })
    }

    fn word_right_pos(&self) -> usize {
        let mut pos = self.cursor;
        let rest: Vec<(usize, char)> = self.text[self.cursor..].char_indices().collect();
        let mut i = 0;
        while i < rest.len() && !Self::is_word(rest[i].1) {
            i += 1;
        }
        while i < rest.len() && Self::is_word(rest[i].1) {
            i += 1;
        }
        pos += rest
            .get(i)
            .map(|(o, _)| *o)
            .unwrap_or(self.text.len() - self.cursor);
        pos
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_left_pos();
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.start;
        }
    }
    pub fn word_right(&mut self) {
        self.cursor = self.word_right_pos();
        if let Some(c) = self.chip_at(self.cursor) {
            self.cursor = c.end;
        }
    }
    pub fn delete_word_back(&mut self) {
        let p = self.word_left_pos();
        self.delete_range(p, self.cursor);
    }
    pub fn delete_word_forward(&mut self) {
        let p = self.word_right_pos();
        let c = self.cursor;
        self.delete_range(c, p);
    }
    pub fn delete_to_line_end(&mut self) {
        let e = self.line_end();
        let c = self.cursor;
        if e == c && c < self.text.len() {
            self.delete_range(c, c + 1);
        } else {
            self.delete_range(c, e);
        }
    }
    pub fn delete_to_line_start(&mut self) {
        let s = self.line_start();
        let c = self.cursor;
        self.delete_range(s, c);
    }
    pub fn delete_line(&mut self) {
        let s = self.line_start();
        let e = self.line_end();
        let e = if e < self.text.len() { e + 1 } else { e };
        self.delete_range(s, e);
    }
}

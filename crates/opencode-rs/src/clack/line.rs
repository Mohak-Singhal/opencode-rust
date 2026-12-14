//! The parts of node `readline` line editing that `text` and `password` reach.

use super::keys::Key;

#[derive(Default, Clone)]
pub(super) struct Line {
    chars: Vec<char>,
    pub(super) cursor: usize,
}

impl Line {
    pub(super) fn text(&self) -> String {
        self.chars.iter().collect()
    }
    pub(super) fn insert(&mut self, s: &str) {
        for c in s.chars() {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }
    fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
    }
    pub(super) fn delete_left(&mut self) {
        if self.cursor > 0 && !self.chars.is_empty() {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }
    fn delete_right(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }
    fn word_left(&self) -> usize {
        // `/^\s*(?:[^\w\s]+|\w+)?/` on the reversed text before the cursor.
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut i = self.cursor;
        while i > 0 && self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i > 0 {
            let word = is_word(self.chars[i - 1]);
            while i > 0 && !self.chars[i - 1].is_whitespace() && is_word(self.chars[i - 1]) == word
            {
                i -= 1;
            }
        }
        i
    }
    fn word_right(&self) -> usize {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let mut i = self.cursor;
        while i < self.chars.len() && self.chars[i].is_whitespace() {
            i += 1;
        }
        if i < self.chars.len() {
            let word = is_word(self.chars[i]);
            while i < self.chars.len()
                && !self.chars[i].is_whitespace()
                && is_word(self.chars[i]) == word
            {
                i += 1;
            }
        }
        i
    }

    /// `Interface._ttyWrite(s, key)` for an interface with no output, history or completer. Returns
    /// true when the key closes the interface (ctrl+d on an empty line).
    pub(super) fn key(&mut self, key: &Key) -> bool {
        let name = key.name.as_deref().unwrap_or("");
        if key.ctrl && key.shift {
            match name {
                "backspace" => {
                    self.chars.drain(..self.cursor);
                    self.cursor = 0;
                }
                "delete" => {
                    self.chars.truncate(self.cursor);
                }
                _ => {}
            }
            return false;
        }
        if key.ctrl {
            match name {
                "h" => self.delete_left(),
                "d" if self.cursor == 0 && self.chars.is_empty() => return true,
                "d" => self.delete_right(),
                "u" => {
                    self.chars.drain(..self.cursor);
                    self.cursor = 0;
                }
                "k" => self.chars.truncate(self.cursor),
                "a" => self.cursor = 0,
                "e" => self.cursor = self.chars.len(),
                "b" => self.cursor = self.cursor.saturating_sub(1),
                "f" => self.cursor = (self.cursor + 1).min(self.chars.len()),
                "w" | "backspace" => {
                    let to = self.word_left();
                    self.chars.drain(to..self.cursor);
                    self.cursor = to;
                }
                "delete" => {
                    let to = self.word_right();
                    self.chars.drain(self.cursor..to);
                }
                "left" => self.cursor = self.word_left(),
                "right" => self.cursor = self.word_right(),
                _ => {}
            }
            return false;
        }
        if key.meta {
            match name {
                "b" => self.cursor = self.word_left(),
                "f" => self.cursor = self.word_right(),
                "d" | "delete" => {
                    let to = self.word_right();
                    self.chars.drain(self.cursor..to);
                }
                "backspace" => {
                    let to = self.word_left();
                    self.chars.drain(to..self.cursor);
                    self.cursor = to;
                }
                _ => {}
            }
            return false;
        }
        match name {
            "return" | "enter" => self.clear(),
            "backspace" => self.delete_left(),
            "delete" => self.delete_right(),
            "left" => self.cursor = self.cursor.saturating_sub(1),
            "right" => self.cursor = (self.cursor + 1).min(self.chars.len()),
            "home" => self.cursor = 0,
            "end" => self.cursor = self.chars.len(),
            "up" | "down" | "escape" => {}
            _ => {
                if let Some(s) = key.ch.as_deref().filter(|s| !s.is_empty()) {
                    self.insert(&s.replace('\r', ""));
                }
            }
        }
        false
    }
}

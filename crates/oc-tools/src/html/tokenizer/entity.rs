//! Tokenizer states for named, numeric and hex character references.

use super::*;

impl Tokenizer {
    pub(super) fn state_before_entity<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        self.entity_excess = 1;
        self.entity_result = 0;
        if c == NUMBER {
            self.state = State::BeforeNumericEntity;
        } else if c == AMP {
            // Two `&` in a row: stay in the current state.
        } else {
            self.trie_index = 0;
            self.trie_current = HTML_DECODE_TREE[0];
            self.state = State::InNamedEntity;
            self.state_in_named_entity(c, sink);
        }
    }

    pub(super) fn state_in_named_entity<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        self.entity_excess += 1;
        self.trie_index = determine_branch(
            &HTML_DECODE_TREE,
            self.trie_current,
            self.trie_index + 1,
            c as u16,
        );
        if self.trie_index < 0 {
            self.emit_named_entity(sink);
            self.index -= 1;
            return;
        }
        self.trie_current = tree_at(&HTML_DECODE_TREE, self.trie_index);
        let masked = self.trie_current & VALUE_LENGTH;
        if masked != 0 {
            let value_length = ((masked >> 14) as i64) - 1;
            if !self.allow_legacy_entity() && c != SEMI {
                self.trie_index += value_length;
            } else {
                let entity_start = self.index - self.entity_excess + 1;
                if entity_start > self.section_start {
                    self.emit_partial(self.section_start, entity_start, sink);
                }
                self.entity_result = self.trie_index as u64;
                self.trie_index += value_length;
                self.entity_excess = 0;
                self.section_start = self.index + 1;
                if value_length == 0 {
                    self.emit_named_entity(sink);
                }
            }
        }
    }

    pub(super) fn emit_named_entity<S: TokenSink>(&mut self, sink: &mut S) {
        self.state = self.base_state;
        if self.entity_result == 0 {
            return;
        }
        let r = self.entity_result as i64;
        let value_length = (tree_at(&HTML_DECODE_TREE, r) & VALUE_LENGTH) >> 14;
        match value_length {
            1 => self.emit_code_point((tree_at(&HTML_DECODE_TREE, r) & !VALUE_LENGTH) as u32, sink),
            2 => self.emit_code_point(tree_at(&HTML_DECODE_TREE, r + 1) as u32, sink),
            3 => {
                self.emit_code_point(tree_at(&HTML_DECODE_TREE, r + 1) as u32, sink);
                self.emit_code_point(tree_at(&HTML_DECODE_TREE, r + 2) as u32, sink);
            }
            _ => {}
        }
    }

    pub(super) fn state_before_numeric_entity<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if (c | 0x20) == LOWER_X {
            self.entity_excess += 1;
            self.state = State::InHexEntity;
        } else {
            self.state = State::InNumericEntity;
            self.state_in_numeric_entity(c, sink);
        }
    }

    pub(super) fn emit_numeric_entity<S: TokenSink>(&mut self, strict: bool, sink: &mut S) {
        let entity_start = self.index - self.entity_excess - 1;
        let number_start = entity_start + 2 + isize::from(self.state == State::InHexEntity);
        if number_start != self.index {
            if entity_start > self.section_start {
                self.emit_partial(self.section_start, entity_start, sink);
            }
            self.section_start = self.index + isize::from(strict);
            self.emit_code_point(replace_code_point(self.entity_result), sink);
        }
        self.state = self.base_state;
    }

    pub(super) fn state_in_numeric_entity<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == SEMI {
            self.emit_numeric_entity(true, sink);
        } else if is_number(c) {
            self.entity_result = self
                .entity_result
                .saturating_mul(10)
                .saturating_add((c - ZERO) as u64);
            self.entity_excess += 1;
        } else {
            if self.allow_legacy_entity() {
                self.emit_numeric_entity(false, sink);
            } else {
                self.state = self.base_state;
            }
            self.index -= 1;
        }
    }

    pub(super) fn state_in_hex_entity<S: TokenSink>(&mut self, c: u8, sink: &mut S) {
        if c == SEMI {
            self.emit_numeric_entity(true, sink);
        } else if is_number(c) {
            self.entity_result = self
                .entity_result
                .saturating_mul(16)
                .saturating_add((c - ZERO) as u64);
            self.entity_excess += 1;
        } else if is_hex_digit(c) {
            self.entity_result = self
                .entity_result
                .saturating_mul(16)
                .saturating_add(((c | 0x20) - LOWER_A + 10) as u64);
            self.entity_excess += 1;
        } else {
            if self.allow_legacy_entity() {
                self.emit_numeric_entity(false, sink);
            } else {
                self.state = self.base_state;
            }
            self.index -= 1;
        }
    }

    pub(super) fn allow_legacy_entity(&self) -> bool {
        self.base_state == State::Text || self.base_state == State::InSpecialTag
    }
}

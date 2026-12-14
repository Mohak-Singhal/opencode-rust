//! Character classes and `v`-mode class sets, plus the hex, decimal, and octal digit readers escapes share.

use super::{
    BACKSLASH, CharSet, R, State, hex_to_int, is_class_set_reserved_double_punctuator_character,
    is_class_set_reserved_punctuator, is_class_set_syntax_character, is_decimal_digit,
    is_hex_digit, is_octal_digit, raise,
};

impl State<'_> {
    pub(super) fn eat_character_class(&mut self) -> R<bool> {
        if self.eat(0x5b) {
            let negate = self.eat(0x5e);
            let result = self.class_contents()?;
            if !self.eat(0x5d) {
                return raise("Unterminated character class");
            }
            if negate && result == CharSet::String {
                return raise("Negated character class may contain strings");
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn class_contents(&mut self) -> R<CharSet> {
        if self.current() == 0x5d {
            return Ok(CharSet::Ok);
        }
        if self.switch_v {
            return self.class_set_expression();
        }
        self.non_empty_class_ranges()?;
        Ok(CharSet::Ok)
    }

    fn non_empty_class_ranges(&mut self) -> R<()> {
        while self.eat_class_atom()? {
            let left = self.last_int_value;
            if self.eat(0x2d) && self.eat_class_atom()? {
                let right = self.last_int_value;
                if self.switch_u && (left == -1.0 || right == -1.0) {
                    return raise("Invalid character class");
                }
                if left != -1.0 && right != -1.0 && left > right {
                    return raise("Range out of order in character class");
                }
            }
        }
        Ok(())
    }

    fn eat_class_atom(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(BACKSLASH) {
            if self.eat_class_escape()? {
                return Ok(true);
            }
            if self.switch_u {
                // Make the same message as V8.
                let ch = self.current();
                if ch == 0x63 || is_octal_digit(ch) {
                    return raise("Invalid class escape");
                }
                return raise("Invalid escape");
            }
            self.pos = start;
        }
        let ch = self.current();
        // acorn would loop forever on an unterminated class; the tokenizer guarantees a closing `]` is found first.
        if ch != 0x5d && ch != -1 {
            self.last_int_value = ch as f64;
            self.advance();
            return Ok(true);
        }
        Ok(false)
    }

    fn eat_class_escape(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(0x62) {
            self.last_int_value = 0x08 as f64;
            return Ok(true);
        }
        if self.switch_u && self.eat(0x2d) {
            self.last_int_value = 0x2d as f64;
            return Ok(true);
        }
        if !self.switch_u && self.eat(0x63) {
            if self.eat_class_control_letter() {
                return Ok(true);
            }
            self.pos = start;
        }
        Ok(self.eat_character_class_escape()? != CharSet::None || self.eat_character_escape()?)
    }

    fn class_set_expression(&mut self) -> R<CharSet> {
        let mut result = CharSet::Ok;
        if self.eat_class_set_range()? {
            // Fall through to the union.
        } else {
            let sub = self.eat_class_set_operand()?;
            if sub == CharSet::None {
                return raise("Invalid character in character class");
            }
            if sub == CharSet::String {
                result = CharSet::String;
            }
            // ClassIntersection
            let start = self.pos;
            while self.eat_chars(&[0x26, 0x26]) {
                if self.current() != 0x26 {
                    let sub = self.eat_class_set_operand()?;
                    if sub != CharSet::None {
                        if sub != CharSet::String {
                            result = CharSet::Ok;
                        }
                        continue;
                    }
                }
                return raise("Invalid character in character class");
            }
            if start != self.pos {
                return Ok(result);
            }
            // ClassSubtraction
            while self.eat_chars(&[0x2d, 0x2d]) {
                if self.eat_class_set_operand()? != CharSet::None {
                    continue;
                }
                return raise("Invalid character in character class");
            }
            if start != self.pos {
                return Ok(result);
            }
        }
        // ClassUnion
        loop {
            if self.eat_class_set_range()? {
                continue;
            }
            let sub = self.eat_class_set_operand()?;
            if sub == CharSet::None {
                return Ok(result);
            }
            if sub == CharSet::String {
                result = CharSet::String;
            }
        }
    }

    fn eat_class_set_range(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat_class_set_character()? {
            let left = self.last_int_value;
            if self.eat(0x2d) && self.eat_class_set_character()? {
                let right = self.last_int_value;
                if left != -1.0 && right != -1.0 && left > right {
                    return raise("Range out of order in character class");
                }
                return Ok(true);
            }
            self.pos = start;
        }
        Ok(false)
    }

    fn eat_class_set_operand(&mut self) -> R<CharSet> {
        if self.eat_class_set_character()? {
            return Ok(CharSet::Ok);
        }
        let result = self.eat_class_string_disjunction()?;
        if result != CharSet::None {
            return Ok(result);
        }
        self.eat_nested_class()
    }

    fn eat_nested_class(&mut self) -> R<CharSet> {
        let start = self.pos;
        if self.eat(0x5b) {
            let negate = self.eat(0x5e);
            let result = self.class_contents()?;
            if self.eat(0x5d) {
                if negate && result == CharSet::String {
                    return raise("Negated character class may contain strings");
                }
                return Ok(result);
            }
            self.pos = start;
        }
        if self.eat(BACKSLASH) {
            let result = self.eat_character_class_escape()?;
            if result != CharSet::None {
                return Ok(result);
            }
            self.pos = start;
        }
        Ok(CharSet::None)
    }

    fn eat_class_string_disjunction(&mut self) -> R<CharSet> {
        let start = self.pos;
        if self.eat_chars(&[BACKSLASH, 0x71]) {
            if self.eat(0x7b) {
                let result = self.class_string_disjunction_contents()?;
                if self.eat(0x7d) {
                    return Ok(result);
                }
            } else {
                // Make the same message as V8.
                return raise("Invalid escape");
            }
            self.pos = start;
        }
        Ok(CharSet::None)
    }

    fn class_string_disjunction_contents(&mut self) -> R<CharSet> {
        let mut result = self.class_string()?;
        while self.eat(0x7c) {
            if self.class_string()? == CharSet::String {
                result = CharSet::String;
            }
        }
        Ok(result)
    }

    fn class_string(&mut self) -> R<CharSet> {
        let mut count = 0;
        while self.eat_class_set_character()? {
            count += 1;
        }
        Ok(if count == 1 {
            CharSet::Ok
        } else {
            CharSet::String
        })
    }

    fn eat_class_set_character(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(BACKSLASH) {
            if self.eat_character_escape()? || self.eat_class_set_reserved_punctuator() {
                return Ok(true);
            }
            if self.eat(0x62) {
                self.last_int_value = 0x08 as f64;
                return Ok(true);
            }
            self.pos = start;
            return Ok(false);
        }
        let ch = self.current();
        if ch < 0
            || (ch == self.lookahead() && is_class_set_reserved_double_punctuator_character(ch))
        {
            return Ok(false);
        }
        if is_class_set_syntax_character(ch) {
            return Ok(false);
        }
        self.advance();
        self.last_int_value = ch as f64;
        Ok(true)
    }

    fn eat_class_set_reserved_punctuator(&mut self) -> bool {
        let ch = self.current();
        if is_class_set_reserved_punctuator(ch) {
            self.last_int_value = ch as f64;
            self.advance();
            return true;
        }
        false
    }

    fn eat_class_control_letter(&mut self) -> bool {
        let ch = self.current();
        if is_decimal_digit(ch) || ch == 0x5f {
            self.last_int_value = (ch % 0x20) as f64;
            self.advance();
            return true;
        }
        false
    }

    pub(super) fn eat_hex_escape_sequence(&mut self) -> R<bool> {
        let start = self.pos;
        if self.eat(0x78) {
            if self.eat_fixed_hex_digits(2) {
                return Ok(true);
            }
            if self.switch_u {
                return raise("Invalid escape");
            }
            self.pos = start;
        }
        Ok(false)
    }

    pub(super) fn eat_decimal_digits(&mut self) -> bool {
        let start = self.pos;
        self.last_int_value = 0.0;
        loop {
            let ch = self.current();
            if !is_decimal_digit(ch) {
                break;
            }
            self.last_int_value = 10.0 * self.last_int_value + (ch - 0x30) as f64;
            self.advance();
        }
        self.pos != start
    }

    pub(super) fn eat_hex_digits(&mut self) -> bool {
        let start = self.pos;
        self.last_int_value = 0.0;
        loop {
            let ch = self.current();
            if !is_hex_digit(ch) {
                break;
            }
            self.last_int_value = 16.0 * self.last_int_value + hex_to_int(ch);
            self.advance();
        }
        self.pos != start
    }

    /// Legacy octal escapes `\0`-`\377`.
    pub(super) fn eat_legacy_octal_escape_sequence(&mut self) -> bool {
        if self.eat_octal_digit() {
            let n1 = self.last_int_value;
            if self.eat_octal_digit() {
                let n2 = self.last_int_value;
                if n1 <= 3.0 && self.eat_octal_digit() {
                    self.last_int_value += n1 * 64.0 + n2 * 8.0;
                } else {
                    self.last_int_value = n1 * 8.0 + n2;
                }
            } else {
                self.last_int_value = n1;
            }
            return true;
        }
        false
    }

    fn eat_octal_digit(&mut self) -> bool {
        let ch = self.current();
        if is_octal_digit(ch) {
            self.last_int_value = (ch - 0x30) as f64;
            self.advance();
            return true;
        }
        self.last_int_value = 0.0;
        false
    }

    pub(super) fn eat_fixed_hex_digits(&mut self, length: usize) -> bool {
        let start = self.pos;
        self.last_int_value = 0.0;
        for _ in 0..length {
            let ch = self.current();
            if !is_hex_digit(ch) {
                self.pos = start;
                return false;
            }
            self.last_int_value = 16.0 * self.last_int_value + hex_to_int(ch);
            self.advance();
        }
        true
    }
}

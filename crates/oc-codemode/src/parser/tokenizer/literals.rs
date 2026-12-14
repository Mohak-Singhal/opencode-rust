//! Literal tokens: regular expressions, numbers, strings, templates, and their escape sequences.

use std::rc::Rc;

use crate::parser::chars::{EOF_CODE, is_identifier_start, is_new_line, push_code_point};
use crate::parser::node::{big_digits_to_decimal, f64_from_radix_digits};
use crate::parser::regexp::validate_regexp_pattern;
use crate::parser::state::{PErr, Parser, R, TokVal};
use crate::parser::tokentype::TT;

impl Parser {
    /// Reads a regular expression literal; `self.pos` is just past the opening slash.
    pub(in crate::parser) fn read_regexp(&mut self) -> R<()> {
        let start = self.pos;
        let mut escaped = false;
        let mut in_class = false;
        loop {
            if self.pos >= self.input.len() {
                return Err(self.raise(start, "Unterminated regular expression"));
            }
            let ch = self.input[self.pos];
            if is_new_line(ch as u32) {
                return Err(self.raise(start, "Unterminated regular expression"));
            }
            if !escaped {
                if ch == b'[' as u16 {
                    in_class = true;
                } else if ch == b']' as u16 && in_class {
                    in_class = false;
                } else if ch == b'/' as u16 && !in_class {
                    break;
                }
                escaped = ch == b'\\' as u16;
            } else {
                escaped = false;
            }
            self.pos += 1;
        }
        let pattern_units = self.input[start..self.pos].to_vec();
        self.pos += 1;
        let flags_start = self.pos;
        let flags = self.read_word1()?;
        if self.contains_esc {
            return Err(self.unexpected_at(flags_start));
        }

        // validateRegExpFlags
        let flag_units: Vec<u16> = flags.encode_utf16().collect();
        let (mut u, mut v) = (false, false);
        for (i, &flag) in flag_units.iter().enumerate() {
            if !"gimuysdv".encode_utf16().any(|f| f == flag) {
                return Err(self.raise(start, "Invalid regular expression flag"));
            }
            if flag_units[i + 1..].contains(&flag) {
                return Err(self.raise(start, "Duplicate regular expression flag"));
            }
            if flag == b'u' as u16 {
                u = true;
            }
            if flag == b'v' as u16 {
                v = true;
            }
        }
        if u && v {
            return Err(self.raise(start, "Invalid regular expression flag"));
        }

        let pattern = String::from_utf16_lossy(&pattern_units);
        if let Err(message) = validate_regexp_pattern(&pattern_units, &flags) {
            return Err(self.raise(
                start,
                &format!("Invalid regular expression: /{pattern}/: {message}"),
            ));
        }
        self.finish_token(
            TT::Regexp,
            TokVal::Regex {
                pattern: Rc::from(pattern),
                flags,
            },
        )
    }

    /// acorn's `readInt(radix, len, maybeLegacyOctalNumericLiteral)`; `None` when no (or not exactly `len`)
    /// digits were read.
    fn read_int(
        &mut self,
        radix: u32,
        len: Option<usize>,
        maybe_legacy_octal: bool,
    ) -> R<Option<f64>> {
        let allow_separators = len.is_none();
        let is_legacy_octal = maybe_legacy_octal && self.cc(self.pos) == 48;
        let start = self.pos;
        let mut total = 0f64;
        let mut last_code = 0u32;
        let mut i = 0usize;
        while len.is_none_or(|l| i < l) {
            let code = self.cc(self.pos);
            if allow_separators && code == 95 {
                if is_legacy_octal {
                    return Err(self.raise(
                        self.pos,
                        "Numeric separator is not allowed in legacy octal numeric literals",
                    ));
                }
                if last_code == 95 {
                    return Err(
                        self.raise(self.pos, "Numeric separator must be exactly one underscore")
                    );
                }
                if i == 0 {
                    return Err(self.raise(
                        self.pos,
                        "Numeric separator is not allowed at the first of digits",
                    ));
                }
                last_code = code;
                i += 1;
                self.pos += 1;
                continue;
            }
            let val = if code == EOF_CODE {
                u32::MAX
            } else if code >= 97 {
                code - 97 + 10
            } else if code >= 65 {
                code - 65 + 10
            } else if (48..=57).contains(&code) {
                code - 48
            } else {
                u32::MAX
            };
            if val >= radix {
                break;
            }
            last_code = code;
            total = total * radix as f64 + val as f64;
            i += 1;
            self.pos += 1;
        }
        if allow_separators && last_code == 95 {
            return Err(self.raise(
                self.pos - 1,
                "Numeric separator is not allowed at the last of digits",
            ));
        }
        if self.pos == start || len.is_some_and(|l| self.pos - start != l) {
            return Ok(None);
        }
        Ok(Some(total))
    }

    pub(super) fn read_radix_number(&mut self, radix: u32) -> R<()> {
        let start = self.pos;
        self.pos += 2;
        let Some(val) = self.read_int(radix, None, false)? else {
            return Err(self.raise(self.start + 2, &format!("Expected number in radix {radix}")));
        };
        if self.cc(self.pos) == 110 {
            let digits: Vec<u32> = self.input[start + 2..self.pos]
                .iter()
                .filter(|&&c| c != b'_' as u16)
                .map(|&c| (c as u8 as char).to_digit(16).unwrap_or(0))
                .collect();
            let decimal = big_digits_to_decimal(&digits, radix);
            self.pos += 1;
            return self.finish_token(TT::Num, TokVal::BigInt(Rc::from(decimal)));
        } else if is_identifier_start(self.full_char_code_at_pos(), true) {
            return Err(self.raise(self.pos, "Identifier directly after number"));
        }
        self.finish_token(TT::Num, TokVal::Num(val))
    }

    pub(super) fn read_number(&mut self, starts_with_dot: bool) -> R<()> {
        let start = self.pos;
        if !starts_with_dot && self.read_int(10, None, true)?.is_none() {
            return Err(self.raise(start, "Invalid number"));
        }
        let mut octal = self.pos - start >= 2 && self.cc(start) == 48;
        if octal && self.strict {
            return Err(self.raise(start, "Invalid number"));
        }
        let mut next = self.cc(self.pos);
        if !octal && !starts_with_dot && next == 110 {
            let digits: String = self.input[start..self.pos]
                .iter()
                .filter(|&&c| c != b'_' as u16)
                .map(|&c| c as u8 as char)
                .collect();
            self.pos += 1;
            if is_identifier_start(self.full_char_code_at_pos(), true) {
                return Err(self.raise(self.pos, "Identifier directly after number"));
            }
            return self.finish_token(TT::Num, TokVal::BigInt(Rc::from(digits)));
        }
        if octal
            && self.input[start..self.pos]
                .iter()
                .any(|&c| c == b'8' as u16 || c == b'9' as u16)
        {
            octal = false;
        }
        if next == 46 && !octal {
            self.pos += 1;
            self.read_int(10, None, false)?;
            next = self.cc(self.pos);
        }
        if (next == 69 || next == 101) && !octal {
            self.pos += 1;
            next = self.cc(self.pos);
            if next == 43 || next == 45 {
                self.pos += 1;
            }
            if self.read_int(10, None, false)?.is_none() {
                return Err(self.raise(start, "Invalid number"));
            }
        }
        if is_identifier_start(self.full_char_code_at_pos(), true) {
            return Err(self.raise(self.pos, "Identifier directly after number"));
        }
        let text: String = self.input[start..self.pos]
            .iter()
            .filter(|&&c| c != b'_' as u16)
            .map(|&c| c as u8 as char)
            .collect();
        let val = if octal {
            let digits: Vec<u32> = text.bytes().map(|b| (b - b'0') as u32).collect();
            f64_from_radix_digits(&digits, 8)
        } else {
            text.parse::<f64>().unwrap_or(f64::NAN)
        };
        self.finish_token(TT::Num, TokVal::Num(val))
    }

    /// Reads the code point of a `\u` escape (`self.pos` is just past the `u`).
    pub(super) fn read_code_point(&mut self) -> R<f64> {
        let ch = self.cc(self.pos);
        if ch == 123 {
            self.pos += 1;
            let code_pos = self.pos;
            let len = crate::parser::chars::find(&self.input, &[b'}' as u16], self.pos)
                .map(|end| end - self.pos);
            // `indexOf` returning -1 makes the requested length negative: no digit is read and the escape is bad.
            let code = self.read_hex_char(len.unwrap_or(0), len.is_none())?;
            self.pos += 1;
            if code > 1_114_111.0 {
                return Err(self.invalid_string_token(code_pos, "Code point out of bounds"));
            }
            Ok(code)
        } else {
            self.read_hex_char(4, false)
        }
    }

    pub(super) fn read_string(&mut self, quote: u32) -> R<()> {
        let mut out: Vec<u16> = Vec::new();
        self.pos += 1;
        let mut chunk_start = self.pos;
        loop {
            if self.pos >= self.input.len() {
                return Err(self.raise(self.start, "Unterminated string constant"));
            }
            let ch = self.input[self.pos] as u32;
            if ch == quote {
                break;
            }
            if ch == 92 {
                out.extend_from_slice(&self.input[chunk_start..self.pos]);
                self.read_escaped_char(false, &mut out)?;
                chunk_start = self.pos;
            } else if ch == 0x2028 || ch == 0x2029 {
                self.pos += 1;
                self.cur_line += 1;
                self.line_start = self.pos;
            } else {
                if is_new_line(ch) {
                    return Err(self.raise(self.start, "Unterminated string constant"));
                }
                self.pos += 1;
            }
        }
        out.extend_from_slice(&self.input[chunk_start..self.pos]);
        self.pos += 1;
        self.finish_token(TT::String, TokVal::Str(Rc::from(out)))
    }

    pub(super) fn try_read_template_token(&mut self) -> R<()> {
        self.in_template_element = true;
        match self.read_tmpl_token() {
            Ok(()) => {}
            Err(PErr::BadTemplateEscape) => self.read_invalid_template_token()?,
            Err(e) => {
                self.in_template_element = false;
                return Err(e);
            }
        }
        self.in_template_element = false;
        Ok(())
    }

    pub(super) fn invalid_string_token(&self, position: usize, message: &str) -> PErr {
        if self.in_template_element {
            PErr::BadTemplateEscape
        } else {
            self.raise(position, message)
        }
    }

    fn read_tmpl_token(&mut self) -> R<()> {
        let mut out: Vec<u16> = Vec::new();
        let mut chunk_start = self.pos;
        loop {
            if self.pos >= self.input.len() {
                return Err(self.raise(self.start, "Unterminated template"));
            }
            let ch = self.input[self.pos] as u32;
            if ch == 96 || (ch == 36 && self.cc(self.pos + 1) == 123) {
                if self.pos == self.start
                    && (self.ty == TT::Template || self.ty == TT::InvalidTemplate)
                {
                    if ch == 36 {
                        self.pos += 2;
                        return self.finish_token(TT::DollarBraceL, TokVal::None);
                    }
                    self.pos += 1;
                    return self.finish_token(TT::BackQuote, TokVal::None);
                }
                out.extend_from_slice(&self.input[chunk_start..self.pos]);
                return self.finish_token(TT::Template, TokVal::Template(Rc::from(out)));
            }
            if ch == 92 {
                out.extend_from_slice(&self.input[chunk_start..self.pos]);
                self.read_escaped_char(true, &mut out)?;
                chunk_start = self.pos;
            } else if is_new_line(ch) {
                out.extend_from_slice(&self.input[chunk_start..self.pos]);
                self.pos += 1;
                match ch {
                    13 | 10 => {
                        if ch == 13 && self.cc(self.pos) == 10 {
                            self.pos += 1;
                        }
                        out.push(10);
                    }
                    _ => out.push(ch as u16),
                }
                self.cur_line += 1;
                self.line_start = self.pos;
                chunk_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
    }

    /// Reads a template token to its end without validating escapes.
    fn read_invalid_template_token(&mut self) -> R<()> {
        while self.pos < self.input.len() {
            let ch = self.input[self.pos];
            match ch {
                92 => self.pos += 1,
                36 | 96 => {
                    if ch == 96 || self.cc(self.pos + 1) == 123 {
                        let raw = Rc::from(&self.input[self.start..self.pos]);
                        return self
                            .finish_token(TT::InvalidTemplate, TokVal::InvalidTemplate(raw));
                    }
                }
                13 | 10 | 0x2028 | 0x2029 => {
                    if ch == 13 && self.cc(self.pos + 1) == 10 {
                        self.pos += 1;
                    }
                    self.cur_line += 1;
                    self.line_start = self.pos + 1;
                }
                _ => {}
            }
            self.pos += 1;
        }
        Err(self.raise(self.start, "Unterminated template"))
    }

    /// Reads an escape sequence (`self.pos` is at the backslash) and appends its value to `out`.
    fn read_escaped_char(&mut self, in_template: bool, out: &mut Vec<u16>) -> R<()> {
        self.pos += 1;
        let ch = self.cc(self.pos);
        self.pos += 1;
        match ch {
            110 => out.push(10),
            114 => out.push(13),
            120 => {
                let code = self.read_hex_char(2, false)?;
                out.push(code as u16);
            }
            117 => {
                let code = self.read_code_point()?;
                push_code_point(out, code as u32);
            }
            116 => out.push(9),
            98 => out.push(8),
            118 => out.push(11),
            102 => out.push(12),
            13 | 10 => {
                if ch == 13 && self.cc(self.pos) == 10 {
                    self.pos += 1;
                }
                self.line_start = self.pos;
                self.cur_line += 1;
            }
            _ => {
                if ch == 56 || ch == 57 {
                    if self.strict {
                        return Err(
                            self.invalid_string_token(self.pos - 1, "Invalid escape sequence")
                        );
                    }
                    if in_template {
                        return Err(self.invalid_string_token(
                            self.pos - 1,
                            "Invalid escape sequence in template string",
                        ));
                    }
                }
                if (48..=55).contains(&ch) {
                    let from = self.pos - 1;
                    let mut len = 0;
                    while len < 3
                        && from + len < self.input.len()
                        && (48..=55).contains(&(self.input[from + len] as u32))
                    {
                        len += 1;
                    }
                    let mut octal = self.input[from..from + len]
                        .iter()
                        .fold(0u32, |acc, &c| acc * 8 + (c as u32 - 48));
                    if octal > 255 {
                        len -= 1;
                        octal /= 8;
                    }
                    self.pos += len - 1;
                    let next = self.cc(self.pos);
                    let is_zero = len == 1 && self.input[from] == b'0' as u16;
                    if (!is_zero || next == 56 || next == 57) && (self.strict || in_template) {
                        let message = if in_template {
                            "Octal literal in template string"
                        } else {
                            "Octal literal in strict mode"
                        };
                        return Err(self.invalid_string_token(self.pos - 1 - len, message));
                    }
                    out.push(octal as u16);
                } else if is_new_line(ch) {
                    // Unicode line terminators after `\` are dropped from the value.
                    self.line_start = self.pos;
                    self.cur_line += 1;
                } else if ch == EOF_CODE {
                    // `String.fromCharCode(NaN)`
                    out.push(0);
                } else {
                    out.push(ch as u16);
                }
            }
        }
        Ok(())
    }

    /// acorn's `readHexChar(len)`. `negative_len` models `indexOf` returning -1 for `\u{` without `}`.
    fn read_hex_char(&mut self, len: usize, negative_len: bool) -> R<f64> {
        let code_pos = self.pos;
        let n = if negative_len {
            None
        } else {
            self.read_int(16, Some(len), false)?
        };
        match n {
            Some(n) => Ok(n),
            None => Err(self.invalid_string_token(code_pos, "Bad character escape sequence")),
        }
    }
}

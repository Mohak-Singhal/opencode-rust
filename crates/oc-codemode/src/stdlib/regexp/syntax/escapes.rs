//! Escapes: unicode escapes, property escapes, atom and character escapes, and escapes inside classes.

use super::{ClassAtom, ErrorCode, Parser, R, Token, ch, hex_value, is_syntax_char, property_kind};

impl Parser<'_> {
    /// After `\u`: `{hex}` (when allowed) or four hex digits, joining an escaped surrogate pair in Unicode mode.
    /// `Ok(None)` when the text does not form an escape (the caller decides whether that is an error).
    pub(super) fn unicode_escape_body(&mut self, braces_allowed: bool) -> R<Option<u32>> {
        if braces_allowed && self.peek_is('{') {
            let save = self.i;
            self.i += 1;
            let mut value: u64 = 0;
            let mut digits = 0;
            while let Some(d) = self.peek().and_then(hex_value) {
                value = (value * 16 + d as u64).min(0x110000);
                digits += 1;
                self.i += 1;
            }
            if digits == 0 || value > 0x10FFFF || !self.try_consume('}') {
                self.i = save;
                return Err(ErrorCode::InvalidUnicodeCodePointEscape);
            }
            return Ok(Some(value as u32));
        }
        let Some(value) = self.hex4() else {
            return Ok(None);
        };
        if (0xD800..0xDC00).contains(&value) && (self.unicode || braces_allowed) {
            let save = self.i;
            if self.try_consume('\\')
                && self.try_consume('u')
                && let Some(t) = self.hex4()
                && (0xDC00..0xE000).contains(&t)
            {
                return Ok(Some(0x10000 + ((value - 0xD800) << 10) + (t - 0xDC00)));
            }
            self.i = save;
        }
        Ok(Some(value))
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0;
        for k in 0..4 {
            value = value * 16 + self.peek_at(k).and_then(hex_value)?;
        }
        self.i += 4;
        Some(value)
    }

    /// `\p{...}` / `\P{...}` after the letter; returns whether it is a property of strings.
    pub(super) fn property(&mut self, negated: bool) -> R<bool> {
        if !self.try_consume('{') {
            return Err(ErrorCode::InvalidUnicodePropertyExpression);
        }
        let start = self.i;
        while let Some(c) = self.peek() {
            if c == ch('}') {
                break;
            }
            let ok = char::from_u32(c)
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '=');
            if !ok {
                return Err(ErrorCode::InvalidUnicodePropertyExpression);
            }
            self.i += 1;
        }
        if self.at_end() || self.i == start {
            return Err(ErrorCode::InvalidUnicodePropertyExpression);
        }
        let body = self.s[start..self.i].to_vec();
        self.i += 1;
        match property_kind(&body, self.sets) {
            None => Err(ErrorCode::InvalidUnicodePropertyExpression),
            Some(true) if negated => Err(ErrorCode::NegatedClassSetMayContainStrings),
            Some(strings) => Ok(strings),
        }
    }

    /// An escape outside a character class.
    pub(super) fn atom_escape(&mut self) -> R<Token> {
        let start = self.i;
        self.i += 1;
        let Some(c) = self.peek() else {
            return Err(ErrorCode::EscapeUnterminated);
        };
        match char::from_u32(c) {
            Some('b') | Some('B') => {
                self.i += 1;
                Ok(Token::None)
            }
            Some('1'..='9') => {
                let n = self.consume_number();
                self.max_backref = self.max_backref.max(n);
                Ok(Token::Atom)
            }
            Some('k') => {
                if self.unicode || self.has_named {
                    self.i += 1;
                    if self.try_consume('<')
                        && let Some(name) = self.group_name()
                    {
                        self.ref_spans.push((start, self.i, name.clone()));
                        self.named_refs.push(name);
                        return Ok(Token::Atom);
                    }
                    return Err(if self.unicode {
                        ErrorCode::InvalidIdentityEscape
                    } else {
                        ErrorCode::InvalidNamedBackReference
                    });
                }
                self.i += 1;
                Ok(Token::Atom)
            }
            _ => {
                self.character_escape(false)?;
                Ok(Token::Atom)
            }
        }
    }

    /// Escapes shared by atoms and class atoms (after the backslash): built-in classes, control and hex escapes,
    /// octal (Annex B), properties, and identity escapes.
    pub(super) fn character_escape(&mut self, in_class: bool) -> R<ClassAtom> {
        let Some(c) = self.peek() else {
            return Err(ErrorCode::EscapeUnterminated);
        };
        let letter = char::from_u32(c);
        match letter {
            Some('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                self.i += 1;
                Ok(ClassAtom::Builtin)
            }
            Some('p' | 'P') if self.unicode => {
                self.i += 1;
                self.property(letter == Some('P'))?;
                Ok(ClassAtom::Builtin)
            }
            Some('f') => self.simple(0x0C),
            Some('n') => self.simple(0x0A),
            Some('r') => self.simple(0x0D),
            Some('t') => self.simple(0x09),
            Some('v') => self.simple(0x0B),
            Some('0') => {
                self.i += 1;
                if self.unicode {
                    if self.peek_is_digit() {
                        return Err(ErrorCode::InvalidOctalEscape);
                    }
                    return Ok(ClassAtom::Char(0));
                }
                Ok(ClassAtom::Char(self.octal_rest(0)))
            }
            Some('1'..='9') => {
                // Only reached inside a class: Annex B octal, or the digit itself for 8 and 9.
                if self.unicode {
                    return Err(ErrorCode::InvalidOctalEscape);
                }
                self.i += 1;
                if c >= ch('8') {
                    return Ok(ClassAtom::Char(c));
                }
                Ok(ClassAtom::Char(self.octal_rest(c - ch('0'))))
            }
            Some('c') => {
                self.i += 1;
                if let Some(next) = self.peek() {
                    let ok = char::from_u32(next).is_some_and(|n| {
                        n.is_ascii_alphabetic()
                            || (in_class && !self.unicode && (n.is_ascii_digit() || n == '_'))
                    });
                    if ok {
                        self.i += 1;
                        return Ok(ClassAtom::Char(next & 31));
                    }
                    if self.unicode {
                        return Err(ErrorCode::InvalidControlLetterEscape);
                    }
                } else if self.unicode {
                    return Err(ErrorCode::InvalidIdentityEscape);
                }
                // Annex B: the backslash is literal and `c` is read again as a pattern character.
                self.i -= 1;
                Ok(ClassAtom::Char(ch('\\')))
            }
            Some('x') => {
                self.i += 1;
                if let (Some(a), Some(b)) = (
                    self.peek().and_then(hex_value),
                    self.peek_at(1).and_then(hex_value),
                ) {
                    self.i += 2;
                    return Ok(ClassAtom::Char(a * 16 + b));
                }
                if self.unicode {
                    return Err(ErrorCode::InvalidIdentityEscape);
                }
                Ok(ClassAtom::Char(c))
            }
            Some('u') => {
                self.i += 1;
                match self.unicode_escape_body(self.unicode)? {
                    Some(v) => Ok(ClassAtom::Char(v)),
                    None if self.unicode => Err(ErrorCode::InvalidUnicodeEscape),
                    None => Ok(ClassAtom::Char(c)),
                }
            }
            _ => {
                if self.unicode {
                    let allowed = is_syntax_char(c) || c == ch('/') || (in_class && c == ch('-'));
                    if !allowed {
                        return Err(ErrorCode::InvalidIdentityEscape);
                    }
                }
                self.i += 1;
                Ok(ClassAtom::Char(c))
            }
        }
    }

    fn simple(&mut self, value: u32) -> R<ClassAtom> {
        self.i += 1;
        Ok(ClassAtom::Char(value))
    }

    fn octal_rest(&mut self, mut value: u32) -> u32 {
        // Up to three octal digits in all, while the value stays within \377.
        for _ in 0..2 {
            match self.peek() {
                Some(d)
                    if (ch('0')..=ch('7')).contains(&d) && value * 8 + (d - ch('0')) <= 0o377 =>
                {
                    value = value * 8 + (d - ch('0'));
                    self.i += 1;
                }
                _ => break,
            }
        }
        value
    }

    /// A class escape outside v-mode (after the backslash).
    pub(super) fn class_escape(&mut self) -> R<ClassAtom> {
        let Some(c) = self.peek() else {
            return Err(ErrorCode::EscapeUnterminated);
        };
        match char::from_u32(c) {
            Some('b') => {
                self.i += 1;
                Ok(ClassAtom::Char(8))
            }
            Some('B') => {
                if self.unicode {
                    return Err(ErrorCode::InvalidIdentityEscape);
                }
                self.i += 1;
                Ok(ClassAtom::Char(c))
            }
            Some('-') if self.unicode => {
                self.i += 1;
                Ok(ClassAtom::Char(c))
            }
            Some('k') => {
                if self.unicode {
                    return Err(ErrorCode::InvalidIdentityEscape);
                }
                if self.has_named {
                    return Err(ErrorCode::InvalidNamedBackReference);
                }
                self.i += 1;
                Ok(ClassAtom::Char(c))
            }
            _ => self.character_escape(true),
        }
    }
}

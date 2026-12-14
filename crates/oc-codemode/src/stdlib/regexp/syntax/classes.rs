//! Character classes: Yarr's range state machine outside v-mode, and v-mode class sets and string disjunctions.

use super::{ClassAtom, ClassState, ErrorCode, MAX_NESTING, Parser, R, ch};

impl Parser<'_> {
    /// `[...]` outside v-mode, with Yarr's range state machine.
    pub(super) fn class(&mut self) -> R<()> {
        self.i += 1;
        self.try_consume('^');
        let mut state = ClassState::Empty;
        loop {
            let Some(c) = self.peek() else {
                return Err(ErrorCode::CharacterClassUnmatched);
            };
            let (atom, hyphen_is_range) = if c == ch(']') {
                self.i += 1;
                return Ok(());
            } else if c == ch('\\') {
                self.i += 1;
                (self.class_escape()?, false)
            } else {
                self.i += 1;
                if self.unicode
                    && (0xD800..0xDC00).contains(&c)
                    && let Some(t) = self.peek()
                    && (0xDC00..0xE000).contains(&t)
                {
                    self.i += 1;
                    (
                        ClassAtom::Char(0x10000 + ((c - 0xD800) << 10) + (t - 0xDC00)),
                        true,
                    )
                } else {
                    (ClassAtom::Char(c), true)
                }
            };
            state = match atom {
                ClassAtom::Char(cp) => self.class_char(state, cp, hyphen_is_range)?,
                ClassAtom::Builtin => self.class_builtin(state)?,
            };
        }
    }

    fn class_char(&self, state: ClassState, cp: u32, hyphen_is_range: bool) -> R<ClassState> {
        let hyphen = hyphen_is_range && cp == ch('-');
        Ok(match state {
            ClassState::AfterCharacterClass if hyphen => ClassState::AfterCharacterClassHyphen,
            ClassState::AfterCharacterClass | ClassState::Empty => ClassState::CachedCharacter(cp),
            ClassState::CachedCharacter(prev) => {
                if hyphen {
                    ClassState::CachedCharacterHyphen(prev)
                } else {
                    ClassState::CachedCharacter(cp)
                }
            }
            ClassState::CachedCharacterHyphen(prev) => {
                if cp < prev {
                    return Err(ErrorCode::CharacterClassRangeOutOfOrder);
                }
                ClassState::Empty
            }
            ClassState::AfterCharacterClassHyphen => {
                if self.unicode {
                    return Err(ErrorCode::CharacterClassRangeInvalid);
                }
                ClassState::Empty
            }
        })
    }

    fn class_builtin(&self, state: ClassState) -> R<ClassState> {
        match state {
            ClassState::CachedCharacterHyphen(_) | ClassState::AfterCharacterClassHyphen
                if self.unicode =>
            {
                Err(ErrorCode::CharacterClassRangeInvalid)
            }
            ClassState::CachedCharacterHyphen(_) | ClassState::AfterCharacterClassHyphen => {
                Ok(ClassState::Empty)
            }
            _ => Ok(ClassState::AfterCharacterClass),
        }
    }

    // ----- v-mode class sets -----

    pub(super) fn class_set_top(&mut self) -> R<()> {
        self.class_set().map(|_| ())
    }

    /// `[...]` in v-mode; returns whether the class may contain strings.
    fn class_set(&mut self) -> R<bool> {
        self.i += 1;
        let negated = self.try_consume('^');
        #[derive(PartialEq, Clone, Copy)]
        enum Op {
            None,
            Union,
            And,
            Sub,
        }
        let mut op = Op::None;
        let mut operands = 0usize;
        // After `&&`/`--` an operand is required; after an operand of an intersection or subtraction an operator.
        let mut need_operand = false;
        let mut strings_union = false;
        let mut strings_first = false;
        let mut strings_all = true;
        loop {
            let Some(c) = self.peek() else {
                return Err(ErrorCode::CharacterClassUnmatched);
            };
            if c == ch(']') && !need_operand {
                self.i += 1;
                break;
            }
            let next = self.peek_at(1);
            let double = |x: char| c == ch(x) && next == Some(ch(x));
            if double('&') || double('-') {
                let this = if c == ch('&') { Op::And } else { Op::Sub };
                if operands == 0 || need_operand {
                    return Err(if need_operand {
                        ErrorCode::InvalidClassSetCharacter
                    } else {
                        ErrorCode::InvalidClassSetOperation
                    });
                }
                if op == Op::Union || (op != Op::None && op != this) {
                    return Err(ErrorCode::InvalidClassSetOperation);
                }
                op = this;
                self.i += 2;
                if self.peek() == Some(c) || self.peek_is(']') {
                    return Err(ErrorCode::InvalidClassSetCharacter);
                }
                need_operand = true;
                continue;
            }
            if matches!(op, Op::And | Op::Sub) && !need_operand {
                return Err(ErrorCode::InvalidClassSetOperation);
            }
            if need_operand && c == ch(']') {
                return Err(ErrorCode::InvalidClassSetCharacter);
            }
            if next == Some(c)
                && char::from_u32(c).is_some_and(|x| "&!#$%*+,.:;<=>?@^`~".contains(x))
            {
                return Err(ErrorCode::InvalidClassSetOperation);
            }
            // One operand, possibly the start of a range.
            let (single, strings) = self.class_set_operand()?;
            let mut was_range = false;
            if self.peek_is('-') && self.peek_at(1) != Some(ch('-')) {
                let Some(start) = single else {
                    return Err(if matches!(op, Op::And | Op::Sub) {
                        ErrorCode::InvalidClassSetOperation
                    } else {
                        ErrorCode::CharacterClassRangeInvalid
                    });
                };
                if matches!(op, Op::And | Op::Sub) {
                    return Err(ErrorCode::InvalidClassSetOperation);
                }
                self.i += 1;
                let Some(next) = self.peek() else {
                    return Err(ErrorCode::CharacterClassUnmatched);
                };
                if next == ch('\\')
                    && matches!(
                        self.peek_at(1).and_then(char::from_u32),
                        Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 'p' | 'P')
                    )
                {
                    return Err(ErrorCode::CharacterClassRangeInvalid);
                }
                if next == ch('[') || (next == ch('\\') && self.peek_at(1) == Some(ch('q'))) {
                    return Err(ErrorCode::InvalidClassSetCharacter);
                }
                let (end, _) = self.class_set_operand()?;
                let Some(end) = end else {
                    return Err(ErrorCode::CharacterClassRangeInvalid);
                };
                if end < start {
                    return Err(ErrorCode::CharacterClassRangeOutOfOrder);
                }
                was_range = true;
            }
            operands += 1;
            if operands == 1 {
                strings_first = strings;
            }
            strings_union |= strings;
            strings_all &= strings;
            match op {
                Op::None if operands > 1 || was_range => op = Op::Union,
                _ => {}
            }
            if matches!(op, Op::And | Op::Sub) {
                need_operand = false;
            }
            if was_range && self.peek_is('-') && self.peek_at(1) != Some(ch('-')) {
                return Err(ErrorCode::InvalidClassSetCharacter);
            }
        }
        let strings = match op {
            Op::And => strings_all,
            Op::Sub => strings_first,
            _ => strings_union,
        };
        if negated && strings {
            return Err(ErrorCode::NegatedClassSetMayContainStrings);
        }
        Ok(strings)
    }

    /// One v-mode operand: `(Some(cp), false)` for a single character, `(None, strings)` otherwise.
    fn class_set_operand(&mut self) -> R<(Option<u32>, bool)> {
        let Some(c) = self.peek() else {
            return Err(ErrorCode::CharacterClassUnmatched);
        };
        if c == ch('[') {
            if self.stack.len() + 1 >= MAX_NESTING {
                return Err(ErrorCode::TooManyDisjunctions);
            }
            let strings = self.class_set()?;
            return Ok((None, strings));
        }
        if c == ch('\\') {
            self.i += 1;
            let Some(e) = self.peek() else {
                return Err(ErrorCode::EscapeUnterminated);
            };
            match char::from_u32(e) {
                Some('q') => {
                    self.i += 1;
                    if !self.try_consume('{') {
                        return Err(ErrorCode::InvalidIdentityEscape);
                    }
                    return Ok((None, self.class_string_disjunction()?));
                }
                Some('b') => {
                    self.i += 1;
                    return Ok((Some(8), false));
                }
                Some('p' | 'P') => {
                    self.i += 1;
                    let strings = self.property(e == ch('P'))?;
                    return Ok((None, strings));
                }
                Some(x) if "&-!#%,:;<=>@`~".contains(x) => {
                    self.i += 1;
                    return Ok((Some(e), false));
                }
                Some('k' | 'B') => return Err(ErrorCode::InvalidIdentityEscape),
                _ => {
                    return Ok(match self.character_escape(true)? {
                        ClassAtom::Char(cp) => (Some(cp), false),
                        ClassAtom::Builtin => (None, false),
                    });
                }
            }
        }
        if char::from_u32(c).is_some_and(|x| "()[]{}/-|".contains(x)) {
            return Err(ErrorCode::InvalidClassSetCharacter);
        }
        if c == ch('&') {
            self.ampersands.push(self.i);
        }
        self.i += 1;
        Ok((Some(c), false))
    }

    /// `\q{...}` after the brace: whether any alternative is not exactly one character.
    fn class_string_disjunction(&mut self) -> R<bool> {
        let mut strings = false;
        let mut length = 0usize;
        loop {
            let Some(c) = self.peek() else {
                return Err(ErrorCode::ClassStringDisjunctionUnmatched);
            };
            if c == ch('}') {
                self.i += 1;
                return Ok(strings || length != 1);
            }
            if c == ch('|') {
                self.i += 1;
                strings |= length != 1;
                length = 0;
                continue;
            }
            if c == ch('\\') {
                self.i += 1;
                if self.at_end() {
                    return Err(ErrorCode::EscapeUnterminated);
                }
                let e = self.peek().expect("at_end was checked just above");
                if e == ch('b') || char::from_u32(e).is_some_and(|x| "&-!#%,:;<=>@`~".contains(x)) {
                    self.i += 1;
                } else {
                    match self.character_escape(true)? {
                        ClassAtom::Char(_) => {}
                        ClassAtom::Builtin => return Err(ErrorCode::InvalidClassSetCharacter),
                    }
                }
                length += 1;
                continue;
            }
            if char::from_u32(c).is_some_and(|x| "()[]{}/-|".contains(x)) {
                return Err(ErrorCode::InvalidClassSetCharacter);
            }
            self.i += 1;
            length += 1;
        }
    }
}

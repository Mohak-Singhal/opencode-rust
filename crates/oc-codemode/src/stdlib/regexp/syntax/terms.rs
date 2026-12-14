//! The pattern walk in Yarr's order: terms, quantifiers, groups and their modifiers, and group names.

use super::{ErrorCode, Group, INFINITE, MAX_NESTING, NameFrame, Parser, R, Token, ch};

impl Parser<'_> {
    pub(super) fn run(&mut self) -> R<()> {
        self.prescan();
        self.frames.push(NameFrame::default());
        self.tokens()?;
        if !self.stack.is_empty() {
            return Err(ErrorCode::MissingParentheses);
        }
        if self.unicode && self.max_backref > self.names.len() as u64 {
            return Err(ErrorCode::InvalidBackreference);
        }
        for name in &self.named_refs {
            if !self
                .names
                .iter()
                .any(|n| n.as_deref() == Some(name.as_str()))
            {
                return Err(ErrorCode::InvalidNamedBackReference);
            }
        }
        Ok(())
    }

    fn tokens(&mut self) -> R<()> {
        let mut last = Token::None;
        while let Some(c) = self.peek() {
            match char::from_u32(c) {
                Some('|') => {
                    self.i += 1;
                    let frame = self
                        .frames
                        .last_mut()
                        .expect("the root name frame is never popped");
                    let current = std::mem::take(&mut frame.current);
                    frame.done.extend(current);
                    last = Token::None;
                }
                Some('(') => {
                    self.paren_begin()?;
                    last = Token::None;
                }
                Some(')') => {
                    last = self.paren_end()?;
                }
                Some('^') | Some('$') => {
                    self.i += 1;
                    last = Token::None;
                }
                Some('.') => {
                    self.i += 1;
                    last = Token::Atom;
                }
                Some('[') => {
                    if self.sets {
                        self.class_set_top()?;
                    } else {
                        self.class()?;
                    }
                    last = Token::Atom;
                }
                Some(']') | Some('}') => {
                    if self.unicode {
                        return Err(ErrorCode::BracketUnmatched);
                    }
                    self.i += 1;
                    last = Token::Atom;
                }
                Some('\\') => {
                    last = self.atom_escape()?;
                }
                Some('*') | Some('+') | Some('?') => {
                    self.i += 1;
                    self.quantifier(last)?;
                    last = Token::None;
                }
                Some('{') => {
                    let save = self.i;
                    self.i += 1;
                    if self.peek_is_digit() {
                        let min = self.consume_number();
                        let mut max = min;
                        if self.try_consume(',') {
                            max = if self.peek_is_digit() {
                                self.consume_number()
                            } else {
                                INFINITE
                            };
                        }
                        if self.try_consume('}') {
                            if min > max {
                                return Err(ErrorCode::QuantifierOutOfOrder);
                            }
                            self.quantifier(last)?;
                            last = Token::None;
                            continue;
                        }
                    }
                    if self.unicode {
                        return Err(ErrorCode::QuantifierIncomplete);
                    }
                    self.i = save + 1;
                    last = Token::Atom;
                }
                _ => {
                    self.i += 1;
                    last = Token::Atom;
                }
            }
        }
        Ok(())
    }

    fn quantifier(&mut self, last: Token) -> R<()> {
        self.try_consume('?');
        match last {
            Token::Atom => Ok(()),
            Token::Lookbehind => Err(ErrorCode::CantQuantifyAtom),
            Token::None => Err(ErrorCode::QuantifierWithoutAtom),
        }
    }

    fn declare_name(&mut self, name: String) -> R<()> {
        if self.frames.iter().any(|f| f.current.contains(&name)) {
            return Err(ErrorCode::DuplicateGroupName);
        }
        self.frames
            .last_mut()
            .expect("the root name frame is never popped")
            .current
            .push(name.clone());
        self.names.push(Some(name));
        Ok(())
    }

    fn push_group(&mut self, group: Group) -> R<()> {
        if self.stack.len() >= MAX_NESTING {
            return Err(ErrorCode::TooManyDisjunctions);
        }
        self.stack.push(group);
        self.frames.push(NameFrame::default());
        Ok(())
    }

    fn paren_begin(&mut self) -> R<()> {
        self.i += 1;
        if !self.try_consume('?') {
            self.names.push(None);
            return self.push_group(Group::Capture);
        }
        let Some(c) = self.peek() else {
            return Err(ErrorCode::ParenthesesTypeInvalid);
        };
        match char::from_u32(c) {
            Some(':') => {
                self.i += 1;
                self.push_group(Group::NonCapture)
            }
            Some('=') | Some('!') => {
                self.i += 1;
                self.push_group(Group::Lookahead)
            }
            Some('<') => {
                self.i += 1;
                if self.try_consume('=') || self.try_consume('!') {
                    return self.push_group(Group::Lookbehind);
                }
                let name = self.group_name().ok_or(ErrorCode::InvalidGroupName)?;
                self.declare_name(name)?;
                self.push_group(Group::Capture)
            }
            Some('i') | Some('m') | Some('s') | Some('-') => self.modifiers(),
            _ => Err(ErrorCode::ParenthesesTypeInvalid),
        }
    }

    /// `(?ims-ims:...)`.
    fn modifiers(&mut self) -> R<()> {
        let flag = |c: Option<u32>| matches!(c.and_then(char::from_u32), Some('i' | 'm' | 's'));
        let mut add: Vec<u32> = Vec::new();
        while flag(self.peek()) {
            let c = self.peek().expect("flag() matched a char");
            if add.contains(&c) {
                return Err(ErrorCode::InvalidRegularExpressionModifier);
            }
            add.push(c);
            self.i += 1;
        }
        if self.try_consume('-') {
            let mut remove: Vec<u32> = Vec::new();
            while flag(self.peek()) {
                let c = self.peek().expect("flag() matched a char");
                if remove.contains(&c) || add.contains(&c) {
                    return Err(ErrorCode::InvalidRegularExpressionModifier);
                }
                remove.push(c);
                self.i += 1;
            }
            if add.is_empty() && remove.is_empty() {
                return Err(ErrorCode::InvalidRegularExpressionModifier);
            }
        }
        if self.at_end() {
            return Err(ErrorCode::MissingParentheses);
        }
        if self.try_consume(':') {
            return self.push_group(Group::Modifier);
        }
        Err(ErrorCode::ParenthesesTypeInvalid)
    }

    fn paren_end(&mut self) -> R<Token> {
        self.i += 1;
        let Some(group) = self.stack.pop() else {
            return Err(ErrorCode::ParenthesesUnmatched);
        };
        let Some(frame) = self.frames.pop() else {
            return Err(ErrorCode::ParenthesesUnmatched);
        };
        let Some(parent) = self.frames.last_mut() else {
            return Err(ErrorCode::ParenthesesUnmatched);
        };
        parent.current.extend(frame.done);
        parent.current.extend(frame.current);
        Ok(match group {
            Group::Lookbehind => Token::Lookbehind,
            Group::Lookahead if self.unicode => Token::None,
            _ => Token::Atom,
        })
    }

    /// One character of a group name, with `\u` escapes and (outside Unicode mode) surrogate pairs combined.
    fn name_char(&mut self) -> Option<u32> {
        let c = self.peek()?;
        if c == ch('\\') {
            self.i += 1;
            if !self.try_consume('u') {
                return None;
            }
            return self.unicode_escape_body(true).ok().flatten();
        }
        self.i += 1;
        if (0xD800..0xDC00).contains(&c)
            && let Some(t) = self.peek()
            && (0xDC00..0xE000).contains(&t)
        {
            self.i += 1;
            return Some(0x10000 + ((c - 0xD800) << 10) + (t - 0xDC00));
        }
        Some(c)
    }

    /// RegExpIdentifierName followed by `>`; the opening `<` is consumed.
    pub(super) fn group_name(&mut self) -> Option<String> {
        let start = self.i;
        let name = self.group_name_body()?;
        self.name_spans.push((start, self.i, name.clone()));
        Some(name)
    }

    fn group_name_body(&mut self) -> Option<String> {
        let mut name = String::new();
        let first = self.name_char()?;
        let c = char::from_u32(first)?;
        if !(c == '$' || c == '_' || unicode_ident::is_xid_start(c)) {
            return None;
        }
        name.push(c);
        loop {
            if self.try_consume('>') {
                return Some(name);
            }
            let next = self.name_char()?;
            let c = char::from_u32(next)?;
            if !(c == '$'
                || c == '\u{200C}'
                || c == '\u{200D}'
                || unicode_ident::is_xid_continue(c))
            {
                return None;
            }
            name.push(c);
        }
    }
}

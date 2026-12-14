//! The invocation operator, whitespace, separators and plain characters.

use super::super::{
    Clause, Hash, Indexable, POWERSHELL_EXPRESSION_RE, POWERSHELL_INDEXABLE_VAR_RE,
    RE_PS_MEMBER_CHAR, RE_PS_VARIABLE_CHAR, char_test, ends_dot_colon,
};
use crate::shell::scan::{O, R, js_space};

use super::{Flow, Scan, Step};

impl Scan<'_> {
    /// The `&` or `.` invocation operator at the start of a command.
    pub(super) fn invocation(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && ((c == '&' && next != Some('&'))
                || (c == '.' && next.is_none_or(|n| js_space(n) || "\"'$(),;{|}&".contains(n))))
        {
            if s.invocation {
                return Err(O::InvalidStructure);
            }
            s.segment = i;
            s.invocation = true;
            s.after = None;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    pub(super) fn whitespace(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let s = &mut self.s;
        if js_space(c) && c != '\n' && c != '\r' {
            let member_operator = s.dynamic_member();
            s.finish_word(i);
            if !member_operator {
                s.reset_member();
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A statement or pipeline separator.
    pub(super) fn separator(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let s = &mut self.s;
        let separator: Option<&str> = if c == '\r' && next == Some('\n') {
            Some("\r\n")
        } else if c == '&' && next == Some('&') {
            Some("&&")
        } else if c == '|' && next == Some('|') {
            Some("||")
        } else {
            match c {
                ';' => Some(";"),
                '|' => Some("|"),
                '&' => Some("&"),
                '\n' => Some("\n"),
                '\r' => Some("\r"),
                _ => None,
            }
        };
        if let Some(separator) = separator {
            if self.close == Some(']') && [";", "|", "||", "&&", "&"].contains(&separator) {
                return Err(O::InvalidStructure);
            }
            if separator == "\n" || separator == "\r" || separator == "\r\n" {
                let prev = s.previous();
                let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&prev);
                if (s.clause.is_some() && s.clause != Some(Clause::Member))
                    || prev.ends_with(',')
                    || member_operator
                {
                    s.finish_word(i);
                    self.index += separator.len() as isize - 1;
                    if !member_operator {
                        s.reset_member();
                    }
                    return Ok(Some(Flow::Next));
                }
                if !s.started && s.words.is_empty() && !s.invocation {
                    self.index += separator.len() as isize - 1;
                    s.reset_member();
                    return Ok(Some(Flow::Next));
                }
            }
            let required = s.dangling || ![";", "\n", "\r", "\r\n"].contains(&separator);
            s.finish_command(i, required);
            s.dangling = ![";", "&", "\n", "\r", "\r\n"].contains(&separator);
            s.statement_head = !s.dangling;
            self.index += separator.len() as isize - 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// Any other character: part of the current word.
    pub(super) fn plain_char(&mut self, t: Step) {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && !s.invocation
            && self.hash != Hash::Switch
            && input.sticky(&POWERSHELL_EXPRESSION_RE, i).is_some()
        {
            s.expression = true;
        }
        self.track_member(t);
        let s = &mut self.s;
        s.after = None;
        s.started = true;
        s.dangling = false;
        s.word.push(c);
    }

    /// Advances the member-access state (`$x.y`, `[t]::m`, `(...)?.z`) by one plain character.
    pub(super) fn track_member(&mut self, t: Step) {
        let Step {
            i,
            c,
            next,
            in_expression,
            at_boundary,
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let next_space = next.is_some_and(js_space);
        let after_next = input.at(i + 2);
        let after_next_space = after_next.is_some_and(js_space);
        let prev_member = s.dynamic_member();
        if (at_boundary || prev_member) && c == '$' {
            if input.sticky(&POWERSHELL_INDEXABLE_VAR_RE, i + 1).is_some() {
                if prev_member {
                    s.has_member_access = true;
                } else {
                    s.member_chain_start = Some(i);
                    s.has_member_access = false;
                }
                s.indexable = Indexable::Variable;
            } else {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Closed {
            s.indexable = if (c == '.' && next != Some('.') && (!next_space || in_expression))
                || (!s.started && c == ':' && next == Some(':'))
                || (!s.started
                    && c == '?'
                    && next == Some('.')
                    && after_next != Some('.')
                    && (!after_next_space || in_expression))
            {
                Indexable::Member
            } else if !s.started && c == '?' && next == Some('[') {
                Indexable::Closed
            } else {
                Indexable::No
            };
            if s.indexable == Indexable::Member {
                s.has_member_access = true;
            } else if s.indexable == Indexable::No {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Variable {
            s.indexable = if (c == '.' && next != Some('.') && (!next_space || in_expression))
                || (c == ':' && next == Some(':'))
            {
                Indexable::Member
            } else if (c == '.' && next == Some('.')) || !char_test(&RE_PS_VARIABLE_CHAR, c) {
                Indexable::No
            } else {
                Indexable::Variable
            };
            if s.indexable == Indexable::Member {
                s.has_member_access = true;
            } else if s.indexable == Indexable::No {
                s.reset_member();
            }
        } else if s.indexable == Indexable::Member {
            s.indexable = if c == '.' && next == Some('.') {
                Indexable::No
            } else if (c == '.' && (!next_space || in_expression))
                || (c == ':' && (next == Some(':') || input.ati(i as isize - 1) == Some(':')))
                || (c == '?' && next == Some('.') && after_next != Some('.'))
                || char_test(&RE_PS_MEMBER_CHAR, c)
            {
                Indexable::Member
            } else {
                Indexable::No
            };
            if s.indexable == Indexable::No {
                s.reset_member();
            }
        }
    }
}

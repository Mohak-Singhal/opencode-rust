//! Quoted strings, escapes and the `--%` stop-parsing token.

use super::super::lexical::{
    powershell_braced_variable, powershell_escape, powershell_stop_parsing,
    powershell_sub_expression,
};
use super::super::{
    Hash, Indexable, POWERSHELL_STOP_PARSING_RE, RE_PS_MEMBER_CHAR, char_test,
    scan_powershell_list, skip, space_at,
};
use crate::shell::scan::{O, R, js_space, js_trim};

use super::{Flow, Scan, Step};

impl Scan<'_> {
    /// Reads the rest of the statement as one verbatim argument after `--%`.
    pub(super) fn stop_parsing_text(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if s.stop_parsing {
            let stop = powershell_stop_parsing(input, i, self.skipped);
            let raw = input.slice(i, stop);
            let text = js_trim(raw);
            if !text.is_empty() {
                let offset = raw.chars().position(|c| !js_space(c)).unwrap_or(0);
                s.word_start = i + offset;
                s.word = text.to_string();
                s.started = true;
                let end = s.word_start + text.chars().count();
                s.finish_word(end);
            }
            s.stop_parsing = false;
            self.index = stop as isize - 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A character inside a quoted string.
    pub(super) fn quoted(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, next, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if let Some(q) = self.quote {
            let mut next_quote = i + 1;
            while skip(self.skipped, next_quote) {
                next_quote += 1;
            }
            if c == q && input.at(next_quote) == Some(q) {
                s.word.push(q);
                self.index = next_quote as isize;
            } else if c == q {
                self.quote = None;
                if self.standalone {
                    s.finish_word(i + 1);
                    s.indexable = Indexable::Closed;
                }
            } else if q == '"' && c == '`' {
                let Some((value, end)) = powershell_escape(input, i, false, self.skipped) else {
                    return Err(O::UnterminatedEscape);
                };
                s.word.push_str(&value);
                self.index = end as isize;
            } else if q == '"' && c == '$' && next == Some('{') {
                let Some(end) = powershell_braced_variable(input, i, self.skipped) else {
                    return Err(O::InvalidStructure);
                };
                s.word.push_str(input.slice(i, end + 1));
                self.index = end as isize;
            } else if q == '"' && c == '$' && next == Some('(') {
                let Some((sub_skipped, raw_end)) =
                    powershell_sub_expression(input, i + 2, false, self.budget, self.skipped)
                else {
                    return Err(O::InvalidStructure);
                };
                let (commands, result_end) = scan_powershell_list(
                    input,
                    i + 2,
                    self.depth + 1,
                    self.budget,
                    Some(')'),
                    Hash::False,
                    Some(&sub_skipped),
                )?;
                s.nested_commands.extend(commands);
                let end = match raw_end {
                    Some(raw) if raw > result_end => raw,
                    _ => result_end,
                };
                s.word.push_str(input.slice(i, end + 1));
                self.index = end as isize;
            } else {
                s.word.push(c);
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    pub(super) fn open_quote(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i, c, at_boundary, ..
        } = t;
        let s = &mut self.s;
        if c == '\'' || c == '"' {
            if !s.started && s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            self.quote = Some(c);
            let dynamic_member = s.dynamic_member();
            self.standalone = at_boundary || (s.expression && !s.redirect_target) || dynamic_member;
            if dynamic_member {
                s.has_member_access = true;
            } else if self.standalone {
                s.member_chain_start = Some(i);
                s.has_member_access = false;
            } else {
                s.reset_member();
            }
            s.started = true;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A backtick escape outside quotes.
    pub(super) fn escape(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '`' {
            let Some((value, end)) =
                powershell_escape(input, i, at_boundary || in_expression, self.skipped)
            else {
                return Err(O::UnterminatedEscape);
            };
            let raw_space = space_at(input, i + 1);
            if (in_expression || at_boundary) && s.started && raw_space {
                s.finish_word(i);
            } else if !at_boundary || !raw_space {
                // At a token boundary escaped whitespace is trivia, not a new argument.
                s.started = true;
                if !(s.indexable == Indexable::Member
                    && value.chars().any(|c| char_test(&RE_PS_MEMBER_CHAR, c)))
                {
                    s.reset_member();
                }
                s.word.push_str(&value);
            }
            self.index = end as isize;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// The `--%` stop-parsing token itself.
    pub(super) fn stop_parsing_token(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && !s.words.is_empty()
            && !s.expression
            && s.clause.is_none()
            && !s.redirect_target
            && input.sticky(&POWERSHELL_STOP_PARSING_RE, i).is_some()
        {
            s.word = "--%".to_string();
            s.started = true;
            s.finish_word(i + 3);
            self.index += 2;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }
}

//! Block and line comments.

use super::super::{Clause, Indexable, RE_PS_TYPE_WORD, ends_dot_colon};
use crate::shell::scan::{O, R, test};

use super::{Flow, Scan, Step};

impl Scan<'_> {
    pub(super) fn block_comment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            at_boundary,
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '<'
            && next == Some('#')
            && (at_boundary || in_expression || s.indexable == Indexable::Member)
        {
            let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&s.previous());
            if s.started {
                s.finish_word(i);
            }
            let Some(end) = input.index_of("#>", i + 2) else {
                return Err(O::InvalidStructure);
            };
            if !member_operator {
                s.reset_member();
            }
            self.index = end as isize + 1;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A `#` comment: ends the current word or command, then skips to the end of the line.
    pub(super) fn line_comment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '#'
            && (at_boundary
                || s.indexable == Indexable::Member
                || (in_expression && !(self.close == Some(']') && test(&RE_PS_TYPE_WORD, &s.word))))
        {
            let prev = s.previous();
            let member_operator = s.indexable == Indexable::Member && ends_dot_colon(&prev);
            if (s.clause.is_some() && s.clause != Some(Clause::Member))
                || prev.ends_with(',')
                || member_operator
            {
                s.finish_word(i);
            } else if !s.words.is_empty() || s.started || s.invocation {
                s.finish_command(i, false);
            }
            s.statement_head = !s.dangling;
            let newline = [input.index_of_char('\n', i), input.index_of_char('\r', i)]
                .into_iter()
                .flatten()
                .min();
            match newline {
                None => {
                    self.index = input.len() as isize;
                    return Ok(Some(Flow::Break));
                }
                Some(newline) => {
                    self.index = if input.is(newline, '\r') && input.is(newline + 1, '\n') {
                        newline + 1
                    } else {
                        newline
                    } as isize;
                    return Ok(Some(Flow::Next));
                }
            }
        }
        Ok(None)
    }
}

//! The `scan_powershell_list` character loop: one `Scan` method per token kind, tried in order.

use super::{Budget, Hash, Ps, Skipped, skip};
use crate::shell::scan::{O, R};

mod block;
mod comment;
mod quote;
mod separator;
mod token;

/// The characters per iteration of the scan loop, read before any state changes.
#[derive(Clone, Copy)]
struct Step {
    i: usize,
    c: char,
    next: Option<char>,
    in_expression: bool,
    at_boundary: bool,
}

/// What the scan loop does after a step.
enum Flow {
    Next,
    Break,
}

/// One `scan_powershell_list` call: the command state plus the loop's cursor and open quote.
pub(super) struct Scan<'a> {
    pub(super) s: Ps<'a>,
    pub(super) depth: usize,
    pub(super) budget: &'a mut Budget,
    pub(super) close: Option<char>,
    pub(super) hash: Hash,
    pub(super) skipped: Option<&'a Skipped>,
    pub(super) quote: Option<char>,
    /// The open quote started its own token (so its close ends the word).
    pub(super) standalone: bool,
    pub(super) index: isize,
}

impl Scan<'_> {
    pub(super) fn run(&mut self) -> R<()> {
        let input = self.s.input;
        let len = input.len();
        loop {
            self.index += 1;
            if self.index as usize >= len {
                break;
            }
            let i = self.index as usize;
            self.budget.remaining -= 1;
            if self.budget.remaining < 0 {
                return Err(O::InvalidStructure);
            }
            if skip(self.skipped, i) {
                continue;
            }
            let s = &mut self.s;
            let c = input.chars[i];
            let next = input.at(i + 1);
            let in_expression = s.expression && !s.redirect_target;
            let at_boundary = !s.started || (!in_expression && s.word.ends_with(','));
            if !s.started {
                s.word_start = i;
            }
            let t = Step {
                i,
                c,
                next,
                in_expression,
                at_boundary,
            };
            match self.step(t)? {
                Flow::Next => continue,
                Flow::Break => break,
            }
        }
        Ok(())
    }

    /// One character, tried against each token kind in order.
    fn step(&mut self, t: Step) -> R<Flow> {
        if let Some(flow) = self.stop_parsing_text(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.quoted(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.open_quote(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.escape(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.stop_parsing_token(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.block_comment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.line_comment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.redirect(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.label(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.keyword(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.assignment(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.here_string(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.braced_variable(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.block(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.closer(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.invocation(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.whitespace(t)? {
            return Ok(flow);
        }
        if let Some(flow) = self.separator(t)? {
            return Ok(flow);
        }
        self.plain_char(t);
        Ok(Flow::Next)
    }
}

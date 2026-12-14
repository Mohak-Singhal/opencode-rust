//! Nested `$(`, `@(`, `@{`, `(`, `{` and `[` blocks and their closers.

use super::super::{After, Clause, Hash, Indexable, Ps, ends_dot_colon, scan_powershell_list};
use crate::shell::scan::{Command, O, R};

use super::{Flow, Scan, Step};

impl Scan<'_> {
    /// A nested `$(`, `@(`, `@{`, `(`, `{` or `[` block, scanned recursively.
    pub(super) fn block(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            in_expression,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let opener = block_opener(s, t);
        if let Some(opener) = opener {
            let token_index = i;
            let open_char = input.chars[opener];
            let dynamic_member_opener = s.dynamic_member();
            let prior_indexable = s.indexable != Indexable::No;
            let is_method_call = c == '('
                && opener == token_index
                && s.member_chain_start.is_some()
                && ((s.indexable == Indexable::Member && s.started && !ends_dot_colon(&s.word))
                    || (s.indexable == Indexable::Closed && !s.started && s.has_member_access));
            let standalone_block = at_boundary || in_expression || c == '(' || open_char == '{';
            let block_close = match open_char {
                '(' => ')',
                '[' => ']',
                _ => '}',
            };
            let block_hash = if open_char == '[' || (c == '@' && open_char == '{') {
                Hash::True
            } else if s.clause == Some(Clause::Switch) && open_char == '{' {
                Hash::Switch
            } else if (s.clause == Some(Clause::Clause) && open_char == '{')
                || (self.close == Some(']') && c == '(' && s.started)
            {
                Hash::Clause
            } else {
                Hash::False
            };
            if s.started && (c == '{' || c == '(' || (c == '@' && at_boundary)) {
                s.finish_word(i);
                if s.stop_parsing {
                    self.index -= 1;
                    return Ok(Some(Flow::Next));
                }
                s.word_start = i;
            }
            if !s.started && s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            let (commands, end) = scan_powershell_list(
                input,
                opener + 1,
                self.depth + 1,
                self.budget,
                Some(block_close),
                block_hash,
                self.skipped,
            )?;
            s.nested_commands.extend(commands);
            s.started = true;
            s.word.push_str(input.slice(i, end + 1));
            self.index = end as isize;
            if let Some(chain_start) = s.member_chain_start.filter(|_| is_method_call) {
                s.finish_word(end + 1);
                let call_resource = input.slice(chain_start, end + 1).to_string();
                let head = input.slice(chain_start, opener).to_string();
                let args = input.slice(opener, end + 1).to_string();
                let word_ends = vec![head.len(), call_resource.len()];
                s.nested_commands.push(Command {
                    resource: call_resource,
                    words: vec![head.clone(), args.clone()],
                    raw_words: vec![head, args],
                    word_ends: Some(word_ends),
                    ..Default::default()
                });
                s.indexable = Indexable::Closed;
                s.has_member_access = false;
            } else if open_char == '[' {
                s.indexable = Indexable::Closed;
                if !prior_indexable {
                    s.member_chain_start = Some(token_index);
                }
                if !input.is(end + 1, '[') {
                    s.finish_word(end + 1);
                }
            } else if standalone_block {
                s.finish_word(end + 1);
                s.indexable = Indexable::Closed;
                if !dynamic_member_opener {
                    s.member_chain_start = Some(token_index);
                }
                s.has_member_access = dynamic_member_opener;
            }
            if (s.clause == Some(Clause::Paren) && c == '(')
                || (s.clause.is_some() && s.clause != Some(Clause::Paren) && c == '{')
            {
                let completed = match s.clause {
                    Some(Clause::Do) => Some(After::Do),
                    Some(Clause::If) => Some(After::If),
                    Some(Clause::Try) => Some(After::Try),
                    _ => None,
                };
                s.clause = Some(Clause::Member);
                s.finish_command(end + 1, false);
                s.after = completed;
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    pub(super) fn closer(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            c, in_expression, ..
        } = t;
        if Some(c) == self.close {
            return Ok(Some(Flow::Break));
        }
        if c == '}' || c == ')' || (c == ']' && in_expression) {
            return Err(O::InvalidStructure);
        }
        Ok(None)
    }
}

/// Where a nested block opens at this character (the `(`/`{` after a `$`/`@` sigil), if one does.
fn block_opener(s: &Ps<'_>, t: Step) -> Option<usize> {
    let Step {
        i,
        c,
        next,
        in_expression,
        at_boundary,
    } = t;
    if (c == '$' || (at_boundary && c == '@')) && next == Some('(') {
        Some(i + 1)
    } else if at_boundary && c == '@' && next == Some('{') {
        Some(i + 1)
    } else if c == '('
        || c == '{'
        || (c == '['
            && (in_expression
                || s.indexable != Indexable::No
                || (!s.started
                    && !s.invocation
                    && (s.words.is_empty()
                        || s.clause == Some(Clause::Block)
                        || s.clause == Some(Clause::Try)))))
    {
        Some(i)
    } else {
        None
    }
}

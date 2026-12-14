//! Redirects, labels, keywords, assignments, here-strings and braced variables.

use super::super::lexical::{
    PsRedirect, powershell_braced_variable, powershell_here_string, powershell_redirect,
};
use super::super::{
    After, Clause, Hash, Indexable, POWERSHELL_AT_OPENER_RE, POWERSHELL_FOREACH_RE,
    POWERSHELL_IN_RE, POWERSHELL_KEYWORD_RE, POWERSHELL_LABEL_RE, POWERSHELL_MERGE_REDIRECT_RE,
    POWERSHELL_PARAM_RE,
};
use crate::shell::scan::{O, R};

use super::{Flow, Scan, Step};

impl Scan<'_> {
    pub(super) fn redirect(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if in_expression && s.started && (c == '>' || (c == '*' && next == Some('>'))) {
            s.finish_word(i);
        }
        let redirect = if !s.started
            && (c == '>'
                || c == '*'
                || (c.is_ascii_digit()
                    && (!s.words.is_empty()
                        || input.sticky(&POWERSHELL_MERGE_REDIRECT_RE, i).is_some())))
        {
            powershell_redirect(input, i)
        } else {
            PsRedirect::None
        };
        match redirect {
            PsRedirect::Invalid => return Err(O::InvalidRedirect),
            PsRedirect::Op(redirect) => {
                if s.redirect_target
                    || s.words.is_empty()
                    || (s.clause.is_some() && s.clause != Some(Clause::Member))
                {
                    return Err(O::InvalidRedirect);
                }
                s.redirect_target = !redirect.contains('&');
                if s.redirect_target {
                    s.has_file_redirect = true;
                }
                s.reset_member();
                self.index += redirect.len() as isize - 1;
                s.command_end = self.index as usize + 1;
                return Ok(Some(Flow::Next));
            }
            PsRedirect::None => {}
        }
        Ok(None)
    }

    /// A loop label (`:name` before `while`/`for`/...).
    pub(super) fn label(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && s.words.is_empty()
            && !s.invocation
            && !s.expression
            && s.clause.is_none()
            && c == ':'
        {
            if let Some(n) = input.sticky(&POWERSHELL_LABEL_RE, i) {
                self.index += n as isize - 1;
                return Ok(Some(Flow::Next));
            }
        }
        Ok(None)
    }

    /// A statement keyword that opens a clause.
    pub(super) fn keyword(&mut self, t: Step) -> R<Option<Flow>> {
        let Step { i, c, .. } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if !s.started
            && !s.invocation
            && s.clause.is_none()
            && (if s.words.is_empty() {
                !s.expression
            } else {
                s.words.iter().all(|w| w.starts_with('['))
            })
            && c.is_ascii_alphabetic()
        {
            let keyword = input
                .sticky(&POWERSHELL_KEYWORD_RE, i)
                .map(|n| input.slice(i, i + n).to_lowercase());
            if let Some(keyword) = keyword.as_deref() {
                let param =
                    || keyword == "param" && input.sticky(&POWERSHELL_PARAM_RE, i).is_some();
                let accept = if !s.words.is_empty() {
                    param() || keyword == "class" || keyword == "enum"
                } else {
                    param()
                        || (keyword == "foreach"
                            && input.sticky(&POWERSHELL_FOREACH_RE, i).is_some())
                        || (keyword == "until" && s.after == Some(After::Do))
                        || ((keyword == "else" || keyword == "elseif")
                            && s.after == Some(After::If))
                        || ((keyword == "catch" || keyword == "finally")
                            && s.after == Some(After::Try))
                        || [
                            "if",
                            "for",
                            "while",
                            "do",
                            "switch",
                            "function",
                            "filter",
                            "workflow",
                            "parallel",
                            "sequence",
                            "configuration",
                            "try",
                            "begin",
                            "process",
                            "end",
                            "clean",
                            "trap",
                            "class",
                            "enum",
                            "data",
                            "dynamicparam",
                            "using",
                            "break",
                            "continue",
                        ]
                        .contains(&keyword)
                };
                if accept {
                    s.expression = matches!(keyword, "class" | "enum" | "break" | "continue");
                    s.clause = Some(match keyword {
                        "using" | "break" | "continue" => Clause::Member,
                        "param" | "until" => Clause::Paren,
                        "while" if s.after == Some(After::Do) => Clause::Paren,
                        "do" => Clause::Do,
                        "if" | "elseif" => Clause::If,
                        "try" | "catch" => Clause::Try,
                        "switch" => Clause::Switch,
                        "class" | "enum" => Clause::Clause,
                        _ => Clause::Block,
                    });
                    s.after = None;
                    self.index += keyword.chars().count() as isize - 1;
                    return Ok(Some(Flow::Next));
                }
                if s.words.is_empty() && matches!(keyword, "return" | "throw" | "exit") {
                    s.after = None;
                    self.index += keyword.chars().count() as isize - 1;
                    return Ok(Some(Flow::Next));
                }
            }
        }
        Ok(None)
    }

    /// An assignment operator or the `in` of a `foreach (... in ...)`: what came before is not a command.
    pub(super) fn assignment(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            in_expression,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        let assign = in_expression
            && s.clause.is_none()
            && (c == '=' || ("-+*/%".contains(c) && next == Some('=')));
        if assign
            || (in_expression
                && self.close == Some(')')
                && !s.started
                && input.sticky(&POWERSHELL_IN_RE, i).is_some())
        {
            if assign {
                s.finish_word(i);
            }
            s.words.clear();
            s.raw_words.clear();
            s.word_ends.clear();
            s.expression = false;
            s.has_file_redirect = false;
            s.reset_member();
            if !assign || c != '=' {
                self.index += 1;
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// `@` at a token boundary: rejects unknown forms, scans here-strings.
    pub(super) fn here_string(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if at_boundary && c == '@' && input.sticky(&POWERSHELL_AT_OPENER_RE, i + 1).is_none() {
            return Err(O::InvalidStructure);
        }
        if at_boundary && c == '@' && (next == Some('\'') || next == Some('"')) {
            if s.started {
                s.finish_word(i);
            }
            s.word_start = i;
            let (commands, source, end) =
                powershell_here_string(input, i, self.depth, self.budget, self.skipped)?;
            if s.words.is_empty() && !s.invocation {
                s.expression = true;
            }
            s.nested_commands.extend(commands);
            s.word = source;
            s.started = true;
            self.index = end as isize;
            s.finish_word(end + 1);
            s.member_chain_start = Some(s.word_start);
            s.has_member_access = false;
            s.indexable = Indexable::Closed;
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }

    /// A `${...}` variable.
    pub(super) fn braced_variable(&mut self, t: Step) -> R<Option<Flow>> {
        let Step {
            i,
            c,
            next,
            at_boundary,
            ..
        } = t;
        let input = self.s.input;
        let s = &mut self.s;
        if c == '$' && next == Some('{') {
            let Some(end) = powershell_braced_variable(input, i, self.skipped) else {
                return Err(O::InvalidStructure);
            };
            if !s.started && s.words.is_empty() && !s.invocation && self.hash != Hash::Switch {
                s.expression = true;
            }
            if s.dynamic_member() {
                s.indexable = Indexable::Closed;
                s.has_member_access = true;
            } else if at_boundary {
                s.member_chain_start = Some(i);
                s.has_member_access = false;
                s.indexable = Indexable::Closed;
            } else {
                s.reset_member();
            }
            s.word.push_str(input.slice(i, end + 1));
            s.started = true;
            self.index = end as isize;
            if s.expression && !s.redirect_target && !input.is(end + 1, '[') {
                s.finish_word(end + 1);
            }
            return Ok(Some(Flow::Next));
        }
        Ok(None)
    }
}

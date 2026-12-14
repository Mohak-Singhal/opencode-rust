//! Atomic expressions: literals, `import(...)`, parenthesized expressions, `new`, and template literals.

use std::rc::Rc;

use super::is_simple_assign_target;
use crate::ast::{Expr, Lit, LitValue, Template, TemplateElement};
use crate::parser::node::{ArrowParam, InFor};
use crate::parser::state::{DestructuringErrors, Parser, R, TokVal};
use crate::parser::tokentype::{Ctx, TT};

impl Parser {
    /// Parses an atomic expression.
    pub(in crate::parser) fn parse_expr_atom(
        &mut self,
        refd: Option<&mut DestructuringErrors>,
        for_init: InFor,
        for_new: bool,
    ) -> R<Expr> {
        // A slash in expression position means the tokenizer read a division where a regexp starts.
        if self.ty == TT::Slash {
            self.read_regexp()?;
        }
        let can_be_arrow = self.potential_arrow_at == self.start as i64;
        let (start, start_loc) = (self.start, self.start_loc);
        match self.ty {
            TT::Super => {
                if !self.allow_super() {
                    return Err(self.raise(self.start, "'super' keyword outside a method"));
                }
                self.next(false)?;
                if self.ty == TT::ParenL && !self.allow_direct_super() {
                    return Err(self.raise(start, "super() call outside constructor of a subclass"));
                }
                if self.ty != TT::Dot && self.ty != TT::BracketL && self.ty != TT::ParenL {
                    return Err(self.unexpected());
                }
                Ok(Expr::Super(self.finish_loc(start, start_loc)))
            }
            TT::This => {
                self.next(false)?;
                Ok(Expr::This(self.finish_loc(start, start_loc)))
            }
            TT::Name => {
                let contains_esc = self.contains_esc;
                let id = self.parse_ident(false)?;
                if !contains_esc
                    && &*id.name == "async"
                    && !self.can_insert_semicolon()
                    && self.eat(TT::Function)?
                {
                    self.override_context(Ctx::FExpr);
                    let f = self.parse_function(start, start_loc, 0, true, for_init)?;
                    return Ok(Expr::Function(f));
                }
                if can_be_arrow && !self.can_insert_semicolon() {
                    if self.eat(TT::Arrow)? {
                        return self.parse_arrow_expression(
                            start,
                            start_loc,
                            vec![ArrowParam::Expr(Expr::Ident(id))],
                            false,
                            for_init,
                        );
                    }
                    if &*id.name == "async"
                        && self.ty == TT::Name
                        && !contains_esc
                        && (!self.potential_arrow_in_for_await
                            || self.word_value() != Some("of")
                            || self.contains_esc)
                    {
                        let id = self.parse_ident(false)?;
                        if self.can_insert_semicolon() || !self.eat(TT::Arrow)? {
                            return Err(self.unexpected());
                        }
                        return self.parse_arrow_expression(
                            start,
                            start_loc,
                            vec![ArrowParam::Expr(Expr::Ident(id))],
                            true,
                            for_init,
                        );
                    }
                }
                Ok(Expr::Ident(id))
            }
            TT::Regexp | TT::Num | TT::String => Ok(Expr::Lit(self.parse_literal()?)),
            TT::Null | TT::True | TT::False => {
                let value = match self.ty {
                    TT::Null => LitValue::Null,
                    ty => LitValue::Bool(ty == TT::True),
                };
                self.next(false)?;
                Ok(Expr::Lit(Lit {
                    value,
                    loc: self.finish_loc(start, start_loc),
                }))
            }
            TT::ParenL => {
                let expr = self.parse_paren_and_distinguish_expression(can_be_arrow, for_init)?;
                if let Some(r) = refd {
                    if r.parenthesized_assign < 0 && !is_simple_assign_target(&expr) {
                        r.parenthesized_assign = start as i64;
                    }
                    if r.parenthesized_bind < 0 {
                        r.parenthesized_bind = start as i64;
                    }
                }
                Ok(expr)
            }
            TT::BracketL => {
                self.next(false)?;
                let elements = self.parse_expr_list(TT::BracketR, true, true, refd)?;
                Ok(Expr::Array {
                    elements,
                    loc: self.finish_loc(start, start_loc),
                })
            }
            TT::BraceL => {
                self.override_context(Ctx::BExpr);
                self.parse_obj_expr(refd)
            }
            TT::Function => {
                self.next(false)?;
                Ok(Expr::Function(self.parse_function(
                    start,
                    start_loc,
                    0,
                    false,
                    InFor::No,
                )?))
            }
            TT::Class => Ok(Expr::Class(self.parse_class(false)?)),
            TT::New => self.parse_new(),
            TT::BackQuote => Ok(Expr::Template(self.parse_template(false)?)),
            TT::Import => self.parse_expr_import(for_new),
            _ => Err(self.unexpected()),
        }
    }

    fn parse_expr_import(&mut self, for_new: bool) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        // `import` is consumed like an identifier, so escapes are checked here.
        if self.contains_esc {
            return Err(self.raise(self.start, "Escape sequence in keyword import"));
        }
        self.next(false)?;
        if self.ty == TT::ParenL && !for_new {
            // Dynamic import.
            self.next(false)?;
            let source = self.parse_maybe_assign(InFor::No, None)?;
            let mut options = None;
            if !self.eat(TT::ParenR)? {
                self.expect(TT::Comma)?;
                if !self.after_trailing_comma(TT::ParenR, false)? {
                    options = Some(Box::new(self.parse_maybe_assign(InFor::No, None)?));
                    if !self.eat(TT::ParenR)? {
                        self.expect(TT::Comma)?;
                        if !self.after_trailing_comma(TT::ParenR, false)? {
                            return Err(self.unexpected());
                        }
                    }
                }
            }
            Ok(Expr::Import {
                source: Box::new(source),
                options,
                loc: self.finish_loc(start, start_loc),
            })
        } else if self.ty == TT::Dot {
            self.next(false)?;
            let contains_esc = self.contains_esc;
            let property = self.parse_ident(true)?;
            if &*property.name != "meta" {
                return Err(self.raise(
                    property.loc.start as usize,
                    "The only valid meta property for import is 'import.meta'",
                ));
            }
            if contains_esc {
                return Err(self.raise(start, "'import.meta' must not contain escaped characters"));
            }
            // `allowImportExportEverywhere` lets `import.meta` parse outside a module; it is unsupported when reached.
            Ok(Expr::Unsupported {
                kind: "MetaProperty",
                loc: self.finish_loc(start, start_loc),
            })
        } else {
            Err(self.unexpected())
        }
    }

    pub(in crate::parser) fn parse_literal(&mut self) -> R<Lit> {
        let value = match &self.value {
            TokVal::Num(n) => LitValue::Number(*n),
            TokVal::BigInt(b) => LitValue::BigInt(b.clone()),
            TokVal::Str(s) => LitValue::String(s.clone()),
            TokVal::Regex { pattern, flags } => LitValue::Regex {
                pattern: pattern.clone(),
                flags: flags.clone(),
            },
            _ => LitValue::Null,
        };
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        Ok(Lit {
            value,
            loc: self.finish_loc(start, start_loc),
        })
    }

    pub(in crate::parser) fn parse_paren_expression(&mut self) -> R<Expr> {
        self.expect(TT::ParenL)?;
        let val = self.parse_expression(InFor::No, None)?;
        self.expect(TT::ParenR)?;
        Ok(val)
    }

    fn parse_paren_and_distinguish_expression(
        &mut self,
        can_be_arrow: bool,
        for_init: InFor,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let (inner_start, inner_start_loc) = (self.start, self.start_loc);
        let mut expr_list: Vec<ArrowParam> = Vec::new();
        let mut first = true;
        let mut last_is_comma = false;
        let mut refd = DestructuringErrors::new();
        let (old_yield, old_await) = (self.yield_pos, self.await_pos);
        let mut spread_start = None;
        self.yield_pos = 0;
        self.await_pos = 0;
        // awaitIdentPos is deliberately not saved, so awaits nested in parameters are still checked.
        while self.ty != TT::ParenR {
            if first {
                first = false;
            } else {
                self.expect(TT::Comma)?;
            }
            if self.after_trailing_comma(TT::ParenR, true)? {
                last_is_comma = true;
                break;
            } else if self.ty == TT::Ellipsis {
                spread_start = Some(self.start);
                expr_list.push(ArrowParam::Rest(self.parse_rest_binding()?));
                if self.ty == TT::Comma {
                    return Err(
                        self.raise(self.start, "Comma is not permitted after the rest element")
                    );
                }
                break;
            } else {
                expr_list.push(ArrowParam::Expr(
                    self.parse_maybe_assign(InFor::No, Some(&mut refd))?,
                ));
            }
        }
        let inner_end = self.last_tok_end;
        self.expect(TT::ParenR)?;

        if can_be_arrow && !self.can_insert_semicolon() && self.eat(TT::Arrow)? {
            self.check_pattern_errors(Some(&refd), false)?;
            self.check_yield_await_in_default_params()?;
            self.yield_pos = old_yield;
            self.await_pos = old_await;
            return self.parse_arrow_expression(start, start_loc, expr_list, false, for_init);
        }

        if expr_list.is_empty() || last_is_comma {
            return Err(self.unexpected_at(self.last_tok_start));
        }
        if let Some(spread_start) = spread_start {
            return Err(self.unexpected_at(spread_start));
        }
        self.check_expression_errors(Some(&refd))?;
        if old_yield != 0 {
            self.yield_pos = old_yield;
        }
        if old_await != 0 {
            self.await_pos = old_await;
        }

        let mut exprs: Vec<Expr> = expr_list
            .into_iter()
            .map(|item| match item {
                ArrowParam::Expr(e) => e,
                // A rest element always failed above.
                ArrowParam::Spread { argument, .. } => argument,
                ArrowParam::Rest(_) => unreachable!("rest elements are rejected before"),
            })
            .collect();
        if exprs.len() > 1 {
            Ok(Expr::Sequence {
                expressions: exprs,
                loc: self.loc(inner_start, inner_start_loc, inner_end),
            })
        } else {
            Ok(exprs.pop().expect("one expression"))
        }
    }

    fn parse_new(&mut self) -> R<Expr> {
        if self.contains_esc {
            return Err(self.raise(self.start, "Escape sequence in keyword new"));
        }
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        if self.ty == TT::Dot {
            self.next(false)?;
            let contains_esc = self.contains_esc;
            let property = self.parse_ident(true)?;
            if &*property.name != "target" {
                return Err(self.raise(
                    property.loc.start as usize,
                    "The only valid meta property for new is 'new.target'",
                ));
            }
            if contains_esc {
                return Err(self.raise(start, "'new.target' must not contain escaped characters"));
            }
            if !self.allow_new_dot_target() {
                return Err(self.raise(
                    start,
                    "'new.target' can only be used in functions and class static block",
                ));
            }
            return Ok(Expr::Unsupported {
                kind: "MetaProperty",
                loc: self.finish_loc(start, start_loc),
            });
        }
        let (inner_start, inner_start_loc) = (self.start, self.start_loc);
        let atom = self.parse_expr_atom(None, InFor::No, true)?;
        let callee = self.parse_subscripts(atom, inner_start, inner_start_loc, true, InFor::No)?;
        let arguments = if self.eat(TT::ParenL)? {
            self.parse_expr_list(TT::ParenR, true, false, None)?
                .into_iter()
                .flatten()
                .collect()
        } else {
            Vec::new()
        };
        Ok(Expr::New {
            callee: Box::new(callee),
            arguments,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_template_element(&mut self, is_tagged: bool) -> R<TemplateElement> {
        let (start, start_loc) = (self.start, self.start_loc);
        let (cooked, raw_src): (Option<Rc<[u16]>>, Rc<[u16]>) = match &self.value {
            TokVal::InvalidTemplate(raw) if self.ty == TT::InvalidTemplate => {
                if !is_tagged {
                    return Err(self.raise(
                        self.start,
                        "Bad escape sequence in untagged template literal",
                    ));
                }
                (None, raw.clone())
            }
            value => {
                let cooked = match value {
                    TokVal::Template(c) => c.clone(),
                    _ => Rc::from(Vec::new()),
                };
                (Some(cooked), Rc::from(&self.input[self.start..self.end]))
            }
        };
        // raw.replace(/\r\n?/g, "\n")
        let mut raw = Vec::with_capacity(raw_src.len());
        let mut i = 0;
        while i < raw_src.len() {
            if raw_src[i] == 13 {
                raw.push(10);
                if raw_src.get(i + 1) == Some(&10) {
                    i += 1;
                }
            } else {
                raw.push(raw_src[i]);
            }
            i += 1;
        }
        self.next(false)?;
        let tail = self.ty == TT::BackQuote;
        Ok(TemplateElement {
            cooked,
            raw: Rc::from(raw),
            tail,
            loc: self.finish_loc(start, start_loc),
        })
    }

    pub(super) fn parse_template(&mut self, is_tagged: bool) -> R<Template> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let mut expressions = Vec::new();
        let mut cur = self.parse_template_element(is_tagged)?;
        let mut tail = cur.tail;
        let mut quasis = vec![cur];
        while !tail {
            if self.ty == TT::Eof {
                return Err(self.raise(self.pos, "Unterminated template literal"));
            }
            self.expect(TT::DollarBraceL)?;
            expressions.push(self.parse_expression(InFor::No, None)?);
            self.expect(TT::BraceR)?;
            cur = self.parse_template_element(is_tagged)?;
            tail = cur.tail;
            quasis.push(cur);
        }
        self.next(false)?;
        Ok(Template {
            quasis,
            expressions,
            loc: self.finish_loc(start, start_loc),
        })
    }
}

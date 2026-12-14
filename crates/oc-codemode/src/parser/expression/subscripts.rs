//! Member access, calls, optional chains, and async-arrow detection on subscript chains.

use super::is_arrow;
use crate::ast::{Expr, ExprOrSpread, Member, MemberProp};
use crate::parser::node::{ArrowParam, InFor};
use crate::parser::state::{DestructuringErrors, Parser, Pos, R};
use crate::parser::tokentype::TT;

impl Parser {
    /// Parses call, dot, and `[]`-subscript expressions.
    pub(in crate::parser) fn parse_expr_subscripts(
        &mut self,
        mut refd: Option<&mut DestructuringErrors>,
        for_init: InFor,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        let expr = self.parse_expr_atom(refd.as_deref_mut(), for_init, false)?;
        let last_is_paren = self.last_tok_end == self.last_tok_start + 1
            && self.input[self.last_tok_start] == b')' as u16;
        if is_arrow(&expr) && !last_is_paren {
            return Ok(expr);
        }
        let result = self.parse_subscripts(expr, start, start_loc, false, for_init)?;
        if let (Some(r), Expr::Member(m)) = (refd, &result) {
            let s = m.loc.start as i64;
            if r.parenthesized_assign >= s {
                r.parenthesized_assign = -1;
            }
            if r.parenthesized_bind >= s {
                r.parenthesized_bind = -1;
            }
            if r.trailing_comma >= s {
                r.trailing_comma = -1;
            }
        }
        Ok(result)
    }

    pub(in crate::parser) fn parse_subscripts(
        &mut self,
        mut base: Expr,
        start: usize,
        start_loc: Pos,
        no_calls: bool,
        for_init: InFor,
    ) -> R<Expr> {
        let maybe_async_arrow = match &base {
            Expr::Ident(id) => {
                &*id.name == "async"
                    && self.last_tok_end == id.loc.end as usize
                    && !self.can_insert_semicolon()
                    && id.loc.end - id.loc.start == 5
                    && self.potential_arrow_at == id.loc.start as i64
            }
            _ => false,
        };
        let mut optional_chained = false;
        // Each link of the chain nests the AST one level deeper and counts towards the nesting limit.
        let depth = self.depth;
        loop {
            self.enter_depth()?;
            let (mut element, changed) = self.parse_subscript(
                base,
                start,
                start_loc,
                no_calls,
                maybe_async_arrow,
                optional_chained,
                for_init,
            )?;
            let optional = match &element {
                Expr::Member(m) => m.optional,
                Expr::Call { optional, .. } => *optional,
                _ => false,
            };
            if optional {
                optional_chained = true;
            }
            if !changed || is_arrow(&element) {
                if optional_chained {
                    element = Expr::Chain {
                        expression: Box::new(element),
                        loc: self.finish_loc(start, start_loc),
                    };
                }
                self.depth = depth;
                return Ok(element);
            }
            base = element;
        }
    }

    fn should_parse_async_arrow(&mut self) -> R<bool> {
        Ok(!self.can_insert_semicolon() && self.eat(TT::Arrow)?)
    }

    /// Parses one subscript; the flag tells whether anything was parsed (acorn's `element === base` test).
    #[allow(clippy::too_many_arguments)]
    fn parse_subscript(
        &mut self,
        base: Expr,
        start: usize,
        start_loc: Pos,
        no_calls: bool,
        maybe_async_arrow: bool,
        optional_chained: bool,
        for_init: InFor,
    ) -> R<(Expr, bool)> {
        let optional = self.eat(TT::QuestionDot)?;
        if no_calls && optional {
            return Err(self.raise(
                self.last_tok_start,
                "Optional chaining cannot appear in the callee of new expressions",
            ));
        }
        let computed = self.eat(TT::BracketL)?;
        if computed
            || (optional && self.ty != TT::ParenL && self.ty != TT::BackQuote)
            || self.eat(TT::Dot)?
        {
            let property = if computed {
                let e = self.parse_expression(InFor::No, None)?;
                self.expect(TT::BracketR)?;
                MemberProp::Computed(Box::new(e))
            } else if self.ty == TT::PrivateId && !matches!(base, Expr::Super(_)) {
                MemberProp::Private(self.parse_private_ident()?)
            } else {
                MemberProp::Ident(self.parse_ident(true)?)
            };
            let loc = self.finish_loc(start, start_loc);
            Ok((
                Expr::Member(Member {
                    object: Box::new(base),
                    property,
                    optional,
                    loc,
                }),
                true,
            ))
        } else if !no_calls && self.eat(TT::ParenL)? {
            let mut refd = DestructuringErrors::new();
            let (old_yield, old_await, old_await_ident) =
                (self.yield_pos, self.await_pos, self.await_ident_pos);
            self.yield_pos = 0;
            self.await_pos = 0;
            self.await_ident_pos = 0;
            let expr_list = self.parse_expr_list(TT::ParenR, true, false, Some(&mut refd))?;
            if maybe_async_arrow && !optional && self.should_parse_async_arrow()? {
                self.check_pattern_errors(Some(&refd), false)?;
                self.check_yield_await_in_default_params()?;
                if self.await_ident_pos > 0 {
                    return Err(self.raise(
                        self.await_ident_pos,
                        "Cannot use 'await' as identifier inside an async function",
                    ));
                }
                self.yield_pos = old_yield;
                self.await_pos = old_await;
                self.await_ident_pos = old_await_ident;
                let params = expr_list
                    .into_iter()
                    .flatten()
                    .map(|e| match e {
                        ExprOrSpread::Expr(e) => ArrowParam::Expr(e),
                        ExprOrSpread::Spread { argument, loc } => {
                            ArrowParam::Spread { argument, loc }
                        }
                    })
                    .collect();
                let arrow =
                    self.parse_arrow_expression(start, start_loc, params, true, for_init)?;
                return Ok((arrow, true));
            }
            self.check_expression_errors(Some(&refd))?;
            if old_yield != 0 {
                self.yield_pos = old_yield;
            }
            if old_await != 0 {
                self.await_pos = old_await;
            }
            if old_await_ident != 0 {
                self.await_ident_pos = old_await_ident;
            }
            let arguments = expr_list.into_iter().flatten().collect();
            let loc = self.finish_loc(start, start_loc);
            Ok((
                Expr::Call {
                    callee: Box::new(base),
                    arguments,
                    optional,
                    loc,
                },
                true,
            ))
        } else if self.ty == TT::BackQuote {
            if optional || optional_chained {
                return Err(self.raise(
                    self.start,
                    "Optional chaining cannot appear in the tag of tagged template expressions",
                ));
            }
            let quasi = self.parse_template(true)?;
            let loc = self.finish_loc(start, start_loc);
            Ok((
                Expr::TaggedTemplate {
                    tag: Box::new(base),
                    quasi,
                    loc,
                },
                true,
            ))
        } else {
            Ok((base, false))
        }
    }
}

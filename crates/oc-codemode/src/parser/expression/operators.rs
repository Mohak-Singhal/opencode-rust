//! Sequence, assignment, conditional, binary-operator, and unary expressions.

use super::{assign_op, binary_op, is_arrow, is_private_field_access, unary_op};
use crate::ast::{Expr, LogicalOp, Pat, UpdateOp};
use crate::parser::node::InFor;
use crate::parser::state::{BIND_NONE, DestructuringErrors, Parser, Pos, R, TokVal};
use crate::parser::tokentype::TT;

impl Parser {
    /// The text of the current operator or keyword-operator token.
    fn op_value(&self) -> &str {
        match &self.value {
            TokVal::Op(op) => op,
            TokVal::Word(w) => w,
            _ => "",
        }
    }

    // ### Expression parsing

    pub(in crate::parser) fn parse_expression(
        &mut self,
        for_init: InFor,
        mut refd: Option<&mut DestructuringErrors>,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        let expr = self.parse_maybe_assign(for_init, refd.as_deref_mut())?;
        if self.ty == TT::Comma {
            let mut expressions = vec![expr];
            while self.eat(TT::Comma)? {
                expressions.push(self.parse_maybe_assign(for_init, refd.as_deref_mut())?);
            }
            return Ok(Expr::Sequence {
                expressions,
                loc: self.finish_loc(start, start_loc),
            });
        }
        Ok(expr)
    }

    pub(in crate::parser) fn parse_maybe_assign(
        &mut self,
        for_init: InFor,
        refd: Option<&mut DestructuringErrors>,
    ) -> R<Expr> {
        self.enter_depth()?;
        let result = self.parse_maybe_assign_inner(for_init, refd);
        self.exit_depth();
        result
    }

    fn parse_maybe_assign_inner(
        &mut self,
        for_init: InFor,
        refd: Option<&mut DestructuringErrors>,
    ) -> R<Expr> {
        if self.is_contextual("yield") {
            if self.in_generator() {
                return self.parse_yield(for_init);
            }
            // The tokenizer assumed an expression is allowed after `yield`, but this is not that kind of yield.
            self.expr_allowed = false;
        }

        let mut own = DestructuringErrors::new();
        let own_destructuring_errors = refd.is_none();
        let (mut old_paren_assign, mut old_trailing_comma, mut old_double_proto) = (-1, -1, -1);
        let refd: &mut DestructuringErrors = match refd {
            Some(r) => {
                old_paren_assign = r.parenthesized_assign;
                old_trailing_comma = r.trailing_comma;
                old_double_proto = r.double_proto;
                r.parenthesized_assign = -1;
                r.trailing_comma = -1;
                r
            }
            None => &mut own,
        };

        let (start, start_loc) = (self.start, self.start_loc);
        if self.ty == TT::ParenL || self.ty == TT::Name {
            self.potential_arrow_at = self.start as i64;
            self.potential_arrow_in_for_await = for_init == InFor::Await;
        }
        let left = self.parse_maybe_conditional(for_init, Some(refd))?;
        if self.ty.is_assign() {
            let op = assign_op(self.op_value());
            let left_start = left.loc().start as i64;
            let is_eq = self.ty == TT::Eq;
            let left_pat = if is_eq {
                self.make_assignable(left, false, Some(refd))?
            } else {
                // Checked below by `check_lval_simple_expr`.
                match left {
                    Expr::Ident(id) => {
                        self.check_lval_ident(&id, BIND_NONE, None)?;
                        Pat::Ident(id)
                    }
                    Expr::Member(m) => Pat::Member(m),
                    other => {
                        self.check_lval_simple_expr(&other)?;
                        unreachable!("check_lval_simple_expr rejects every other expression")
                    }
                }
            };
            if !own_destructuring_errors {
                refd.parenthesized_assign = -1;
                refd.trailing_comma = -1;
                refd.double_proto = -1;
            }
            if refd.shorthand_assign >= left_start {
                // Reset because the shorthand default was used correctly.
                refd.shorthand_assign = -1;
            }
            if is_eq {
                self.check_lval_pattern(&left_pat, BIND_NONE, None)?;
            }
            self.next(false)?;
            let right = self.parse_maybe_assign(for_init, None)?;
            if old_double_proto > -1 {
                refd.double_proto = old_double_proto;
            }
            return Ok(Expr::Assign {
                op,
                left: Box::new(left_pat),
                right: Box::new(right),
                loc: self.finish_loc(start, start_loc),
            });
        } else if own_destructuring_errors {
            self.check_expression_errors(Some(refd))?;
        }
        if old_paren_assign > -1 {
            refd.parenthesized_assign = old_paren_assign;
        }
        if old_trailing_comma > -1 {
            refd.trailing_comma = old_trailing_comma;
        }
        Ok(left)
    }

    fn parse_maybe_conditional(
        &mut self,
        for_init: InFor,
        mut refd: Option<&mut DestructuringErrors>,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        let expr = self.parse_expr_ops(for_init, refd.as_deref_mut())?;
        if self.has_expression_errors(refd.as_deref()) {
            return Ok(expr);
        }
        if self.eat(TT::Question)? {
            let consequent = self.parse_maybe_assign(InFor::No, None)?;
            self.expect(TT::Colon)?;
            let alternate = self.parse_maybe_assign(for_init, None)?;
            return Ok(Expr::Conditional {
                test: Box::new(expr),
                consequent: Box::new(consequent),
                alternate: Box::new(alternate),
                loc: self.finish_loc(start, start_loc),
            });
        }
        Ok(expr)
    }

    fn parse_expr_ops(
        &mut self,
        for_init: InFor,
        mut refd: Option<&mut DestructuringErrors>,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        let expr = self.parse_maybe_unary(refd.as_deref_mut(), false, false, for_init)?;
        if self.has_expression_errors(refd.as_deref()) {
            return Ok(expr);
        }
        if expr.loc().start as usize == start && is_arrow(&expr) {
            return Ok(expr);
        }
        self.parse_expr_op(expr, start, start_loc, -1, for_init)
    }

    /// Operator-precedence parsing of binary operators.
    fn parse_expr_op(
        &mut self,
        left: Expr,
        left_start: usize,
        left_start_loc: Pos,
        min_prec: i32,
        for_init: InFor,
    ) -> R<Expr> {
        // acorn recurses once per operator; each link of the chain counts towards the nesting limit.
        let depth = self.depth;
        let result = self.parse_expr_op_chain(left, left_start, left_start_loc, min_prec, for_init);
        self.depth = depth;
        result
    }

    fn parse_expr_op_chain(
        &mut self,
        mut left: Expr,
        left_start: usize,
        left_start_loc: Pos,
        min_prec: i32,
        for_init: InFor,
    ) -> R<Expr> {
        loop {
            let Some(prec) = self.ty.binop() else {
                return Ok(left);
            };
            if for_init.is_set() && self.ty == TT::In {
                return Ok(left);
            }
            let mut prec = prec as i32;
            if prec <= min_prec {
                return Ok(left);
            }
            self.enter_depth()?;
            let logical = self.ty == TT::LogicalOr || self.ty == TT::LogicalAnd;
            let coalesce = self.ty == TT::Coalesce;
            if coalesce {
                // `??` binds like `&&` so that its right side cannot hold an unparenthesized logical expression.
                prec = TT::LogicalAnd.binop().unwrap_or(2) as i32;
            }
            let op = self.op_value().to_string();
            self.next(false)?;
            let (start, start_loc) = (self.start, self.start_loc);
            let operand = self.parse_maybe_unary(None, false, false, for_init)?;
            let right = self.parse_expr_op(operand, start, start_loc, prec, for_init)?;
            let node = self.build_binary(
                left_start,
                left_start_loc,
                left,
                right,
                &op,
                logical || coalesce,
            )?;
            if (logical && self.ty == TT::Coalesce)
                || (coalesce && (self.ty == TT::LogicalOr || self.ty == TT::LogicalAnd))
            {
                return Err(self.raise(
                    self.start,
                    "Logical expressions and coalesce expressions cannot be mixed. Wrap either by parentheses",
                ));
            }
            left = node;
        }
    }

    fn build_binary(
        &mut self,
        start: usize,
        start_loc: Pos,
        left: Expr,
        right: Expr,
        op: &str,
        logical: bool,
    ) -> R<Expr> {
        if let Expr::PrivateName(id) = &right {
            return Err(self.raise(
                id.loc.start as usize,
                "Private identifier can only be left side of binary expression",
            ));
        }
        let loc = self.finish_loc(start, start_loc);
        let (left, right) = (Box::new(left), Box::new(right));
        Ok(if logical {
            let op = match op {
                "||" => LogicalOp::Or,
                "&&" => LogicalOp::And,
                _ => LogicalOp::Nullish,
            };
            Expr::Logical {
                op,
                left,
                right,
                loc,
            }
        } else {
            Expr::Binary {
                op: binary_op(op),
                left,
                right,
                loc,
            }
        })
    }

    /// Parses unary operators, both prefix and postfix.
    pub(in crate::parser) fn parse_maybe_unary(
        &mut self,
        refd: Option<&mut DestructuringErrors>,
        saw_unary: bool,
        inc_dec: bool,
        for_init: InFor,
    ) -> R<Expr> {
        self.enter_depth()?;
        let result = self.parse_maybe_unary_inner(refd, saw_unary, inc_dec, for_init);
        self.exit_depth();
        result
    }

    fn parse_maybe_unary_inner(
        &mut self,
        mut refd: Option<&mut DestructuringErrors>,
        mut saw_unary: bool,
        inc_dec: bool,
        for_init: InFor,
    ) -> R<Expr> {
        let (start, start_loc) = (self.start, self.start_loc);
        let mut expr;
        if self.is_contextual("await") && self.can_await() {
            expr = self.parse_await(for_init)?;
            saw_unary = true;
        } else if self.ty.prefix() {
            let update = self.ty == TT::IncDec;
            let op = self.op_value().to_string();
            self.next(false)?;
            let argument = self.parse_maybe_unary(None, true, update, for_init)?;
            self.check_expression_errors(refd.as_deref())?;
            if update {
                self.check_lval_simple_expr(&argument)?;
            } else if self.strict && op == "delete" && matches!(argument, Expr::Ident(_)) {
                return Err(self.raise(start, "Deleting local variable in strict mode"));
            } else if op == "delete" && is_private_field_access(&argument) {
                return Err(self.raise(start, "Private fields can not be deleted"));
            } else {
                saw_unary = true;
            }
            let loc = self.finish_loc(start, start_loc);
            expr = if update {
                let op = if op == "++" {
                    UpdateOp::Increment
                } else {
                    UpdateOp::Decrement
                };
                Expr::Update {
                    op,
                    prefix: true,
                    argument: Box::new(argument),
                    loc,
                }
            } else {
                Expr::Unary {
                    op: unary_op(&op),
                    argument: Box::new(argument),
                    loc,
                }
            };
        } else if !saw_unary && self.ty == TT::PrivateId {
            if for_init.is_set() || self.private_name_stack.is_empty() {
                return Err(self.unexpected());
            }
            let id = self.parse_private_ident()?;
            // Only valid as the left side of `#x in obj`.
            if self.ty != TT::In {
                return Err(self.unexpected());
            }
            expr = Expr::PrivateName(id);
        } else {
            expr = self.parse_expr_subscripts(refd.as_deref_mut(), for_init)?;
            if self.has_expression_errors(refd.as_deref()) {
                return Ok(expr);
            }
            while self.ty.postfix() && !self.can_insert_semicolon() {
                self.check_lval_simple_expr(&expr)?;
                let op = if self.op_value() == "++" {
                    UpdateOp::Increment
                } else {
                    UpdateOp::Decrement
                };
                self.next(false)?;
                expr = Expr::Update {
                    op,
                    prefix: false,
                    argument: Box::new(expr),
                    loc: self.finish_loc(start, start_loc),
                };
            }
        }

        if !inc_dec && self.eat(TT::Starstar)? {
            if saw_unary {
                return Err(self.unexpected_at(self.last_tok_start));
            }
            let right = self.parse_maybe_unary(None, false, false, for_init)?;
            return self.build_binary(start, start_loc, expr, right, "**", false);
        }
        Ok(expr)
    }
}

//! Function and arrow-function expressions, function bodies, and parameter checks.

use std::collections::HashSet;
use std::rc::Rc;

use super::{FUNC_HANGING_STATEMENT, FUNC_NULLABLE_ID, FUNC_STATEMENT, is_simple_param_list};
use crate::ast::{Block, Expr, Function, FunctionBody, FunctionKind, Ident, Pat};
use crate::parser::node::{ArrowParam, InFor};
use crate::parser::state::{BIND_OUTSIDE, BIND_VAR, Parser, Pos, R, SCOPE_ARROW, function_flags};
use crate::parser::tokentype::TT;

impl Parser {
    /// Parses a function declaration or expression (after the `function` keyword).
    pub(in crate::parser) fn parse_function(
        &mut self,
        start: usize,
        start_loc: Pos,
        statement: u8,
        is_async: bool,
        for_init: InFor,
    ) -> R<Rc<Function>> {
        if self.ty == TT::Star && statement & FUNC_HANGING_STATEMENT != 0 {
            return Err(self.unexpected());
        }
        let generator = self.eat(TT::Star)?;
        let mut id = None;
        if statement & FUNC_STATEMENT != 0
            && !(statement & FUNC_NULLABLE_ID != 0 && self.ty != TT::Name)
        {
            let ident = self.parse_ident(false)?;
            if statement & FUNC_HANGING_STATEMENT == 0 {
                // Sloppy-mode plain function declarations follow Annex B (BIND_FUNCTION).
                let binding = if self.strict || generator || is_async {
                    if self.treat_functions_as_var() {
                        BIND_VAR
                    } else {
                        super::super::state::BIND_LEXICAL
                    }
                } else {
                    super::super::state::BIND_FUNCTION
                };
                self.check_lval_ident(&ident, binding, None)?;
            }
            id = Some(ident);
        }
        let (old_yield, old_await, old_await_ident) =
            (self.yield_pos, self.await_pos, self.await_ident_pos);
        self.yield_pos = 0;
        self.await_pos = 0;
        self.await_ident_pos = 0;
        self.enter_scope(function_flags(is_async, generator));
        if statement & FUNC_STATEMENT == 0 {
            id = if self.ty == TT::Name {
                Some(self.parse_ident(false)?)
            } else {
                None
            };
        }
        self.expect(TT::ParenL)?;
        let params = self.parse_params()?;
        self.check_yield_await_in_default_params()?;
        let body = self.parse_function_body(&params, id.as_ref(), start, false, false, for_init)?;
        self.yield_pos = old_yield;
        self.await_pos = old_await;
        self.await_ident_pos = old_await_ident;
        let kind = if statement & FUNC_STATEMENT != 0 {
            FunctionKind::Declaration
        } else {
            FunctionKind::Expression
        };
        Ok(Rc::new(Function {
            kind,
            id,
            params,
            body,
            is_async,
            is_generator: generator,
            loc: self.finish_loc(start, start_loc),
        }))
    }

    /// Parses an arrow function's body for the given (not yet converted) parameters.
    pub(in crate::parser) fn parse_arrow_expression(
        &mut self,
        start: usize,
        start_loc: Pos,
        params: Vec<ArrowParam>,
        is_async: bool,
        for_init: InFor,
    ) -> R<Expr> {
        let (old_yield, old_await, old_await_ident) =
            (self.yield_pos, self.await_pos, self.await_ident_pos);
        self.enter_scope(function_flags(is_async, false) | SCOPE_ARROW);
        self.yield_pos = 0;
        self.await_pos = 0;
        self.await_ident_pos = 0;
        let params = self.assignable_params(params)?;
        let body = self.parse_function_body(&params, None, start, true, false, for_init)?;
        self.yield_pos = old_yield;
        self.await_pos = old_await;
        self.await_ident_pos = old_await_ident;
        Ok(Expr::Function(Rc::new(Function {
            kind: FunctionKind::Arrow,
            id: None,
            params,
            body,
            is_async,
            is_generator: false,
            loc: self.finish_loc(start, start_loc),
        })))
    }

    /// Parses a function body and checks the parameters; exits the function scope.
    pub(super) fn parse_function_body(
        &mut self,
        params: &[Pat],
        id: Option<&Ident>,
        fn_start: usize,
        is_arrow_function: bool,
        is_method: bool,
        for_init: InFor,
    ) -> R<FunctionBody> {
        let is_expression = is_arrow_function && self.ty != TT::BraceL;
        let old_strict = self.strict;
        let mut use_strict = false;

        let body = if is_expression {
            let expr = self.parse_maybe_assign(for_init, None)?;
            self.check_params(params, false)?;
            FunctionBody::Expr(Box::new(expr))
        } else {
            let non_simple = !is_simple_param_list(params);
            if !old_strict || non_simple {
                use_strict = self.strict_directive(self.end);
                if use_strict && non_simple {
                    return Err(self.raise(
                        fn_start,
                        "Illegal 'use strict' directive in function with non-simple parameter list",
                    ));
                }
            }
            let old_labels = std::mem::take(&mut self.labels);
            if use_strict {
                self.strict = true;
            }
            let allow_duplicates = !old_strict
                && !use_strict
                && !is_arrow_function
                && !is_method
                && is_simple_param_list(params);
            self.check_params(params, allow_duplicates)?;
            if self.strict
                && let Some(id) = id
            {
                self.check_lval_ident(id, BIND_OUTSIDE, None)?;
            }
            let mut block: Block = self.parse_block(false, use_strict && !old_strict)?;
            self.adapt_directive_prologue(&mut block.body);
            self.labels = old_labels;
            FunctionBody::Block(block)
        };
        self.exit_scope();
        Ok(body)
    }

    fn check_params(&mut self, params: &[Pat], allow_duplicates: bool) -> R<()> {
        let mut name_hash: HashSet<Rc<str>> = HashSet::new();
        for param in params {
            let clashes = if allow_duplicates {
                None
            } else {
                Some(&mut name_hash)
            };
            self.check_lval_inner_pattern(param, BIND_VAR, clashes)?;
        }
        Ok(())
    }
}

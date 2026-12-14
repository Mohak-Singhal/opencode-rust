//! Control-flow statements (`break`/`continue`, loops, `switch`, `try`, labels), blocks, and variable declarations.

use super::StmtContext;
use crate::ast::{
    Block, CatchClause, Expr, ForHead, ForInit, Ident, Pat, Stmt, SwitchCase, VarDecl,
    VarDeclarator, VarKind,
};
use crate::parser::expression::{FUNC_HANGING_STATEMENT, FUNC_STATEMENT};
use crate::parser::node::InFor;
use crate::parser::state::{
    BIND_LEXICAL, BIND_NONE, BIND_SIMPLE_CATCH, BIND_VAR, DestructuringErrors, Label, LabelKind,
    Parser, R, SCOPE_SIMPLE_CATCH,
};
use crate::parser::tokentype::TT;

impl Parser {
    pub(super) fn parse_break_continue_statement(&mut self, is_break: bool) -> R<Stmt> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let label = if self.eat(TT::Semi)? || self.insert_semicolon() {
            None
        } else if self.ty != TT::Name {
            return Err(self.unexpected());
        } else {
            let label = self.parse_ident(false)?;
            self.semicolon()?;
            Some(label)
        };

        // Verify that there is an actual destination to break or continue to.
        let found = self.labels.iter().any(|lab| {
            let name_matches = match &label {
                None => true,
                Some(l) => lab.name.as_deref() == Some(&*l.name),
            };
            name_matches
                && ((lab.kind != LabelKind::None && (is_break || lab.kind == LabelKind::Loop))
                    || (label.is_some() && is_break))
        });
        if !found {
            let keyword = if is_break { "break" } else { "continue" };
            return Err(self.raise(start, &format!("Unsyntactic {keyword}")));
        }
        let loc = self.finish_loc(start, start_loc);
        Ok(if is_break {
            Stmt::Break { label, loc }
        } else {
            Stmt::Continue { label, loc }
        })
    }

    pub(super) fn parse_for_statement(&mut self) -> R<Stmt> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let await_at = if self.can_await() && self.eat_contextual("await")? {
            Some(self.last_tok_start)
        } else {
            None
        };
        self.labels.push(Label::loop_label());
        self.enter_scope(0);
        self.expect(TT::ParenL)?;
        if self.ty == TT::Semi {
            if let Some(at) = await_at {
                return Err(self.unexpected_at(at));
            }
            return self.parse_for(start, start_loc, None);
        }
        let is_let = self.is_let(None);
        if self.ty == TT::Var || self.ty == TT::Const || is_let {
            let (init_start, init_start_loc) = (self.start, self.start_loc);
            let kind = if is_let {
                VarKind::Let
            } else if self.ty == TT::Const {
                VarKind::Const
            } else {
                VarKind::Var
            };
            self.next(false)?;
            let declarations = self.parse_var(true, kind, false)?;
            let init = VarDecl {
                kind,
                declarations,
                loc: self.finish_loc(init_start, init_start_loc),
            };
            return self.parse_for_after_init(start, start_loc, init, await_at);
        }
        let starts_with_let = self.is_contextual("let");

        let using_kind = if self.is_using(true) {
            Some(VarKind::Using)
        } else if self.is_await_using(true) {
            Some(VarKind::AwaitUsing)
        } else {
            None
        };
        if let Some(kind) = using_kind {
            let (init_start, init_start_loc) = (self.start, self.start_loc);
            self.next(false)?;
            if kind == VarKind::AwaitUsing {
                self.next(false)?;
            }
            let declarations = self.parse_var(true, kind, false)?;
            let init = VarDecl {
                kind,
                declarations,
                loc: self.finish_loc(init_start, init_start_loc),
            };
            return self.parse_for_after_init(start, start_loc, init, await_at);
        }

        let contains_esc = self.contains_esc;
        let mut refd = DestructuringErrors::new();
        let init_pos = self.start;
        let init = if await_at.is_some() {
            self.parse_expr_subscripts(Some(&mut refd), InFor::Await)?
        } else {
            self.parse_expression(InFor::Yes, Some(&mut refd))?
        };
        let is_for_of = self.ty != TT::In && self.is_contextual("of");
        if self.ty == TT::In || is_for_of {
            let mut is_await = false;
            if let Some(at) = await_at {
                if self.ty == TT::In {
                    return Err(self.unexpected_at(at));
                }
                is_await = true;
            } else if is_for_of
                && let Expr::Ident(id) = &init
                && id.loc.start as usize == init_pos
                && !contains_esc
                && &*id.name == "async"
            {
                return Err(self.unexpected());
            }
            if starts_with_let && is_for_of {
                return Err(self.raise(
                    init.loc().start as usize,
                    "The left-hand side of a for-of loop may not start with 'let'.",
                ));
            }
            let pat = self.make_assignable(init, false, Some(&refd))?;
            self.check_lval_pattern(&pat, BIND_NONE, None)?;
            return self.parse_for_in(start, start_loc, ForHead::Pat(pat), is_await);
        } else {
            self.check_expression_errors(Some(&refd))?;
        }
        if let Some(at) = await_at {
            return Err(self.unexpected_at(at));
        }
        self.parse_for(start, start_loc, Some(ForInit::Expr(init)))
    }

    fn parse_for_after_init(
        &mut self,
        start: usize,
        start_loc: super::super::state::Pos,
        init: VarDecl,
        await_at: Option<usize>,
    ) -> R<Stmt> {
        if (self.ty == TT::In || self.is_contextual("of")) && init.declarations.len() == 1 {
            if self.ty == TT::In
                && let Some(at) = await_at
            {
                return Err(self.unexpected_at(at));
            }
            return self.parse_for_in(start, start_loc, ForHead::Var(init), await_at.is_some());
        }
        if let Some(at) = await_at {
            return Err(self.unexpected_at(at));
        }
        self.parse_for(start, start_loc, Some(ForInit::Var(init)))
    }

    fn parse_for(
        &mut self,
        start: usize,
        start_loc: super::super::state::Pos,
        init: Option<ForInit>,
    ) -> R<Stmt> {
        self.expect(TT::Semi)?;
        let test = if self.ty == TT::Semi {
            None
        } else {
            Some(self.parse_expression(InFor::No, None)?)
        };
        self.expect(TT::Semi)?;
        let update = if self.ty == TT::ParenR {
            None
        } else {
            Some(self.parse_expression(InFor::No, None)?)
        };
        self.expect(TT::ParenR)?;
        let body = self.parse_statement(StmtContext::of("for"), false)?;
        self.exit_scope();
        self.labels.pop();
        Ok(Stmt::For {
            init,
            test,
            update,
            body: Box::new(body),
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_for_in(
        &mut self,
        start: usize,
        start_loc: super::super::state::Pos,
        init: ForHead,
        is_await: bool,
    ) -> R<Stmt> {
        let is_for_in = self.ty == TT::In;
        self.next(false)?;
        if let ForHead::Var(decl) = &init {
            let first = &decl.declarations[0];
            if first.init.is_some()
                && (!is_for_in
                    || self.strict
                    || decl.kind != VarKind::Var
                    || !matches!(first.id, Pat::Ident(_)))
            {
                let what = if is_for_in { "for-in" } else { "for-of" };
                return Err(self.raise(
                    decl.loc.start as usize,
                    &format!("{what} loop variable declaration may not have an initializer"),
                ));
            }
        }
        let right = if is_for_in {
            self.parse_expression(InFor::No, None)?
        } else {
            self.parse_maybe_assign(InFor::No, None)?
        };
        self.expect(TT::ParenR)?;
        let body = Box::new(self.parse_statement(StmtContext::of("for"), false)?);
        self.exit_scope();
        self.labels.pop();
        let loc = self.finish_loc(start, start_loc);
        Ok(if is_for_in {
            Stmt::ForIn {
                left: init,
                right,
                body,
                loc,
            }
        } else {
            Stmt::ForOf {
                left: init,
                right,
                body,
                is_await,
                loc,
            }
        })
    }

    pub(super) fn parse_function_statement(
        &mut self,
        start: usize,
        start_loc: super::super::state::Pos,
        is_async: bool,
        declaration_position: bool,
    ) -> R<Stmt> {
        self.next(false)?;
        let flags = FUNC_STATEMENT
            | if declaration_position {
                0
            } else {
                FUNC_HANGING_STATEMENT
            };
        let f = self.parse_function(start, start_loc, flags, is_async, InFor::No)?;
        Ok(Stmt::FunctionDecl(f))
    }

    pub(super) fn parse_switch_statement(&mut self) -> R<Stmt> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let discriminant = self.parse_paren_expression()?;
        let mut cases: Vec<SwitchCase> = Vec::new();
        self.expect(TT::BraceL)?;
        self.labels.push(Label::switch_label());
        self.enter_scope(0);

        // The case being filled: its test, statements and start.
        let mut cur: Option<(Option<Expr>, Vec<Stmt>, usize, super::super::state::Pos)> = None;
        let mut saw_default = false;
        while self.ty != TT::BraceR {
            if self.ty == TT::Case || self.ty == TT::Default {
                let is_case = self.ty == TT::Case;
                if let Some((test, consequent, s, sl)) = cur.take() {
                    cases.push(SwitchCase {
                        test,
                        consequent,
                        loc: self.finish_loc(s, sl),
                    });
                }
                let (case_start, case_start_loc) = (self.start, self.start_loc);
                self.next(false)?;
                let test = if is_case {
                    Some(self.parse_expression(InFor::No, None)?)
                } else {
                    if saw_default {
                        return Err(self.raise(self.last_tok_start, "Multiple default clauses"));
                    }
                    saw_default = true;
                    None
                };
                cur = Some((test, Vec::new(), case_start, case_start_loc));
                self.expect(TT::Colon)?;
            } else {
                let Some((_, consequent, _, _)) = cur.as_mut() else {
                    return Err(self.unexpected());
                };
                let stmt = self.parse_statement(None, false)?;
                consequent.push(stmt);
            }
        }
        self.exit_scope();
        if let Some((test, consequent, s, sl)) = cur.take() {
            cases.push(SwitchCase {
                test,
                consequent,
                loc: self.finish_loc(s, sl),
            });
        }
        self.next(false)?;
        self.labels.pop();
        Ok(Stmt::Switch {
            discriminant,
            cases,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_catch_clause_param(&mut self) -> R<Pat> {
        let param = self.parse_binding_atom()?;
        let simple = matches!(param, Pat::Ident(_));
        self.enter_scope(if simple { SCOPE_SIMPLE_CATCH } else { 0 });
        self.check_lval_pattern(
            &param,
            if simple {
                BIND_SIMPLE_CATCH
            } else {
                BIND_LEXICAL
            },
            None,
        )?;
        self.expect(TT::ParenR)?;
        Ok(param)
    }

    pub(super) fn parse_try_statement(&mut self) -> R<Stmt> {
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let block = self.parse_block(true, false)?;
        let mut handler = None;
        if self.ty == TT::Catch {
            let (clause_start, clause_start_loc) = (self.start, self.start_loc);
            self.next(false)?;
            let param = if self.eat(TT::ParenL)? {
                Some(self.parse_catch_clause_param()?)
            } else {
                self.enter_scope(0);
                None
            };
            let body = self.parse_block(false, false)?;
            self.exit_scope();
            handler = Some(CatchClause {
                param,
                body,
                loc: self.finish_loc(clause_start, clause_start_loc),
            });
        }
        let finalizer = if self.eat(TT::Finally)? {
            Some(self.parse_block(true, false)?)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.raise(start, "Missing catch or finally clause"));
        }
        Ok(Stmt::Try {
            block,
            handler,
            finalizer,
            loc: self.finish_loc(start, start_loc),
        })
    }

    pub(super) fn parse_labeled_statement(
        &mut self,
        start: usize,
        start_loc: super::super::state::Pos,
        label: Ident,
        context: Option<StmtContext>,
    ) -> R<Stmt> {
        let name = label.name.clone();
        if self
            .labels
            .iter()
            .any(|l| l.name.as_deref() == Some(&*name))
        {
            return Err(self.raise(
                label.loc.start as usize,
                &format!("Label '{name}' is already declared"),
            ));
        }
        let kind = if self.ty.is_loop() {
            LabelKind::Loop
        } else if self.ty == TT::Switch {
            LabelKind::Switch
        } else {
            LabelKind::None
        };
        let cur_start = self.start;
        for l in self.labels.iter_mut().rev() {
            if l.statement_start == Some(start) {
                // Update information about previous labels on this statement.
                l.statement_start = Some(cur_start);
                l.kind = kind;
            } else {
                break;
            }
        }
        self.labels.push(Label {
            name: Some(name),
            kind,
            statement_start: Some(cur_start),
        });
        let body = self.parse_statement(Some(StmtContext::with_label(context)), false)?;
        self.labels.pop();
        Ok(Stmt::Labeled {
            label,
            body: Box::new(body),
            loc: self.finish_loc(start, start_loc),
        })
    }

    pub(super) fn parse_expression_statement(
        &mut self,
        expr: Expr,
        start: usize,
        start_loc: super::super::state::Pos,
    ) -> R<Stmt> {
        self.semicolon()?;
        Ok(Stmt::Expr {
            expr,
            directive: None,
            loc: self.finish_loc(start, start_loc),
        })
    }

    /// Parses a braced block; `exit_strict` leaves strict mode before the closing brace's successor is read.
    pub(in crate::parser) fn parse_block(
        &mut self,
        create_new_lexical_scope: bool,
        exit_strict: bool,
    ) -> R<Block> {
        let (start, start_loc) = (self.start, self.start_loc);
        let mut body = Vec::new();
        self.expect(TT::BraceL)?;
        if create_new_lexical_scope {
            self.enter_scope(0);
        }
        while self.ty != TT::BraceR {
            body.push(self.parse_statement(None, false)?);
        }
        if exit_strict {
            self.strict = false;
        }
        self.next(false)?;
        if create_new_lexical_scope {
            self.exit_scope();
        }
        Ok(Block {
            body,
            loc: self.finish_loc(start, start_loc),
        })
    }

    /// Parses a list of variable declarators.
    pub(super) fn parse_var(
        &mut self,
        is_for: bool,
        kind: VarKind,
        allow_missing_initializer: bool,
    ) -> R<Vec<VarDeclarator>> {
        let mut declarations = Vec::new();
        loop {
            let (start, start_loc) = (self.start, self.start_loc);
            let id = if matches!(kind, VarKind::Using | VarKind::AwaitUsing) {
                Pat::Ident(self.parse_ident(false)?)
            } else {
                self.parse_binding_atom()?
            };
            self.check_lval_pattern(
                &id,
                if kind == VarKind::Var {
                    BIND_VAR
                } else {
                    BIND_LEXICAL
                },
                None,
            )?;
            let init = if self.eat(TT::Eq)? {
                Some(self.parse_maybe_assign(InFor::from_bool(is_for), None)?)
            } else if !allow_missing_initializer
                && kind == VarKind::Const
                && !(self.ty == TT::In || self.is_contextual("of"))
            {
                return Err(self.unexpected());
            } else if !allow_missing_initializer
                && matches!(kind, VarKind::Using | VarKind::AwaitUsing)
                && self.ty != TT::In
                && !self.is_contextual("of")
            {
                return Err(self.raise(
                    self.last_tok_end,
                    &format!("Missing initializer in {} declaration", kind.as_str()),
                ));
            } else if !allow_missing_initializer
                && !matches!(id, Pat::Ident(_))
                && !(is_for && (self.ty == TT::In || self.is_contextual("of")))
            {
                return Err(self.raise(
                    self.last_tok_end,
                    "Complex binding patterns require an initialization value",
                ));
            } else {
                None
            };
            declarations.push(VarDeclarator {
                id,
                init,
                loc: self.finish_loc(start, start_loc),
            });
            if !self.eat(TT::Comma)? {
                break;
            }
        }
        Ok(declarations)
    }
}

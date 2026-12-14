//! Statement parsing (acorn's `statement.js`), including the class syntax the AST only keeps as unsupported.

use super::chars::{has_line_break, skip_white_space};
use super::node::InFor;
use super::state::{Label, Parser, R};
use super::tokentype::TT;
use crate::ast;
use crate::ast::{Expr, Stmt, VarDecl, VarKind};

mod classes;
mod control;
mod modules;

/// acorn's statement `context` argument (`"if"`, `"label"`, `"iflabel"`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StmtContext {
    base: &'static str,
    label: bool,
}

impl StmtContext {
    const fn of(base: &'static str) -> Option<StmtContext> {
        Some(StmtContext { base, label: false })
    }

    /// `context === "if"` / `context === "label"`.
    fn is_exactly(self, s: &str) -> bool {
        if s == "label" {
            self.base.is_empty() && self.label
        } else {
            self.base == s && !self.label
        }
    }

    /// The context of a labeled statement's body.
    fn with_label(ctx: Option<StmtContext>) -> StmtContext {
        match ctx {
            Some(c) => StmtContext {
                base: c.base,
                label: true,
            },
            None => StmtContext {
                base: "",
                label: true,
            },
        }
    }
}

impl Parser {
    pub(super) fn parse_top_level(&mut self) -> R<ast::Program> {
        let mut body = Vec::new();
        while self.ty != TT::Eof {
            body.push(self.parse_statement(None, true)?);
        }
        self.adapt_directive_prologue(&mut body);
        self.next(false)?;
        let loc = ast::Loc {
            line: 1,
            column: 0,
            start: 0,
            end: self.last_tok_end as u32,
        };
        Ok(ast::Program { body, loc })
    }

    /// Parses a single statement.
    pub(super) fn parse_statement(
        &mut self,
        context: Option<StmtContext>,
        top_level: bool,
    ) -> R<Stmt> {
        self.enter_depth()?;
        let result = self.parse_statement_inner(context, top_level);
        self.exit_depth();
        result
    }

    fn parse_statement_inner(&mut self, context: Option<StmtContext>, top_level: bool) -> R<Stmt> {
        let mut starttype = self.ty;
        let (start, start_loc) = (self.start, self.start_loc);
        let mut kind = None;
        if self.is_let(context.is_some().then_some("")) {
            starttype = TT::Var;
            kind = Some(VarKind::Let);
        }

        match starttype {
            TT::Break | TT::Continue => self.parse_break_continue_statement(starttype == TT::Break),
            TT::Debugger => {
                self.next(false)?;
                self.semicolon()?;
                Ok(Stmt::Unsupported {
                    kind: "DebuggerStatement",
                    loc: self.finish_loc(start, start_loc),
                })
            }
            TT::Do => self.parse_do_statement(start, start_loc),
            TT::For => self.parse_for_statement(),
            TT::Function => {
                // A function is allowed as the sole body of an if statement or labeled statement (sloppy mode only),
                // but not of a labeled statement that is itself the body of an if statement.
                if let Some(ctx) = context
                    && (self.strict || (!ctx.is_exactly("if") && !ctx.is_exactly("label")))
                {
                    return Err(self.unexpected());
                }
                self.parse_function_statement(start, start_loc, false, context.is_none())
            }
            TT::Class => {
                if context.is_some() {
                    return Err(self.unexpected());
                }
                let class = self.parse_class(true)?;
                Ok(Stmt::ClassDecl(class))
            }
            TT::If => self.parse_if_statement(start, start_loc),
            TT::Return => self.parse_return_statement(start, start_loc),
            TT::Switch => self.parse_switch_statement(),
            TT::Throw => self.parse_throw_statement(start, start_loc),
            TT::Try => self.parse_try_statement(),
            TT::Const | TT::Var => self.parse_var_statement(start, start_loc, kind, context),
            TT::While => self.parse_while_statement(start, start_loc),
            TT::With => {
                if self.strict {
                    return Err(self.raise(self.start, "'with' in strict mode"));
                }
                self.next(false)?;
                self.parse_paren_expression()?;
                self.parse_statement(StmtContext::of("with"), false)?;
                Ok(Stmt::Unsupported {
                    kind: "WithStatement",
                    loc: self.finish_loc(start, start_loc),
                })
            }
            TT::BraceL => Ok(Stmt::Block(self.parse_block(true, false)?)),
            TT::Semi => {
                self.next(false)?;
                Ok(Stmt::Empty(self.finish_loc(start, start_loc)))
            }
            TT::Export | TT::Import => {
                self.parse_module_statement(start, start_loc, starttype, top_level)
            }
            _ => self.parse_other_statement(start, start_loc, starttype, context, top_level),
        }
    }

    fn parse_do_statement(&mut self, start: usize, start_loc: super::state::Pos) -> R<Stmt> {
        self.next(false)?;
        self.labels.push(Label::loop_label());
        let body = self.parse_statement(StmtContext::of("do"), false)?;
        self.labels.pop();
        self.expect(TT::While)?;
        let test = self.parse_paren_expression()?;
        self.eat(TT::Semi)?;
        Ok(Stmt::DoWhile {
            body: Box::new(body),
            test,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_if_statement(&mut self, start: usize, start_loc: super::state::Pos) -> R<Stmt> {
        self.next(false)?;
        let test = self.parse_paren_expression()?;
        let consequent = self.parse_statement(StmtContext::of("if"), false)?;
        let alternate = if self.eat(TT::Else)? {
            Some(Box::new(
                self.parse_statement(StmtContext::of("if"), false)?,
            ))
        } else {
            None
        };
        Ok(Stmt::If {
            test,
            consequent: Box::new(consequent),
            alternate,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_return_statement(&mut self, start: usize, start_loc: super::state::Pos) -> R<Stmt> {
        self.next(false)?;
        let argument = if self.eat(TT::Semi)? || self.insert_semicolon() {
            None
        } else {
            let arg = self.parse_expression(InFor::No, None)?;
            self.semicolon()?;
            Some(arg)
        };
        Ok(Stmt::Return {
            argument,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_throw_statement(&mut self, start: usize, start_loc: super::state::Pos) -> R<Stmt> {
        self.next(false)?;
        if has_line_break(&self.input, self.last_tok_end, self.start) {
            return Err(self.raise(self.last_tok_end, "Illegal newline after throw"));
        }
        let argument = self.parse_expression(InFor::No, None)?;
        self.semicolon()?;
        Ok(Stmt::Throw {
            argument,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_var_statement(
        &mut self,
        start: usize,
        start_loc: super::state::Pos,
        kind: Option<VarKind>,
        context: Option<StmtContext>,
    ) -> R<Stmt> {
        let kind = kind.unwrap_or(if self.ty == TT::Const {
            VarKind::Const
        } else {
            VarKind::Var
        });
        if context.is_some() && kind != VarKind::Var {
            return Err(self.unexpected());
        }
        self.next(false)?;
        let declarations = self.parse_var(false, kind, false)?;
        self.semicolon()?;
        Ok(Stmt::VarDecl(VarDecl {
            kind,
            declarations,
            loc: self.finish_loc(start, start_loc),
        }))
    }

    fn parse_while_statement(&mut self, start: usize, start_loc: super::state::Pos) -> R<Stmt> {
        self.next(false)?;
        let test = self.parse_paren_expression()?;
        self.labels.push(Label::loop_label());
        let body = self.parse_statement(StmtContext::of("while"), false)?;
        self.labels.pop();
        Ok(Stmt::While {
            test,
            body: Box::new(body),
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_module_statement(
        &mut self,
        start: usize,
        start_loc: super::state::Pos,
        starttype: TT,
        top_level: bool,
    ) -> R<Stmt> {
        if starttype == TT::Import {
            let next = skip_white_space(&self.input, self.pos);
            let next_ch = self.cc(next);
            if next_ch == 40 || next_ch == 46 {
                let expr = self.parse_expression(InFor::No, None)?;
                return self.parse_expression_statement(expr, start, start_loc);
            }
        }
        // `allowImportExportEverywhere`: declarations parse anywhere; only top-level ones see `exports`.
        if starttype == TT::Import {
            self.parse_import(start, start_loc)
        } else {
            self.parse_export(start, start_loc, top_level)
        }
    }

    fn parse_other_statement(
        &mut self,
        start: usize,
        start_loc: super::state::Pos,
        starttype: TT,
        context: Option<StmtContext>,
        top_level: bool,
    ) -> R<Stmt> {
        if self.is_async_function() {
            if context.is_some() {
                return Err(self.unexpected());
            }
            self.next(false)?;
            return self.parse_function_statement(start, start_loc, true, context.is_none());
        }
        let using_kind = if self.is_await_using(false) {
            Some(VarKind::AwaitUsing)
        } else if self.is_using(false) {
            Some(VarKind::Using)
        } else {
            None
        };
        if let Some(kind) = using_kind {
            if top_level {
                return Err(self.raise(
                    self.start,
                    "Using declaration cannot appear in the top level when source type is `script`",
                ));
            }
            if kind == VarKind::AwaitUsing {
                if !self.can_await() {
                    return Err(self.raise(
                        self.start,
                        "Await using cannot appear outside of async function",
                    ));
                }
                self.next(false)?;
            }
            self.next(false)?;
            let declarations = self.parse_var(false, kind, false)?;
            self.semicolon()?;
            return Ok(Stmt::VarDecl(VarDecl {
                kind,
                declarations,
                loc: self.finish_loc(start, start_loc),
            }));
        }

        let expr = self.parse_expression(InFor::No, None)?;
        if starttype == TT::Name && matches!(expr, Expr::Ident(_)) && self.eat(TT::Colon)? {
            let Expr::Ident(id) = expr else {
                unreachable!("checked above")
            };
            return self.parse_labeled_statement(start, start_loc, id, context);
        }
        self.parse_expression_statement(expr, start, start_loc)
    }
}

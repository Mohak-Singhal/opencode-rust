//! Expression lists, identifiers and reserved-word checks, `yield`, `await`, and directive prologues.

use std::rc::Rc;

use crate::ast::{Expr, ExprOrSpread, Ident, Lit, LitValue, Stmt};
use crate::parser::node::InFor;
use crate::parser::state::{DestructuringErrors, Parser, R, SCOPE_VAR};
use crate::parser::tokentype::TT;

impl Parser {
    /// Parses a comma-separated expression list up to `close` (which it consumes).
    pub(super) fn parse_expr_list(
        &mut self,
        close: TT,
        allow_trailing_comma: bool,
        allow_empty: bool,
        mut refd: Option<&mut DestructuringErrors>,
    ) -> R<Vec<Option<ExprOrSpread>>> {
        let mut elts = Vec::new();
        let mut first = true;
        while !self.eat(close)? {
            if !first {
                self.expect(TT::Comma)?;
                if allow_trailing_comma && self.after_trailing_comma(close, false)? {
                    break;
                }
            } else {
                first = false;
            }
            let elt = if allow_empty && self.ty == TT::Comma {
                None
            } else if self.ty == TT::Ellipsis {
                let (start, start_loc) = (self.start, self.start_loc);
                self.next(false)?;
                let argument = self.parse_maybe_assign(InFor::No, refd.as_deref_mut())?;
                let spread = ExprOrSpread::Spread {
                    argument,
                    loc: self.finish_loc(start, start_loc),
                };
                if let Some(r) = refd.as_deref_mut()
                    && self.ty == TT::Comma
                    && r.trailing_comma < 0
                {
                    r.trailing_comma = self.start as i64;
                }
                Some(spread)
            } else {
                Some(ExprOrSpread::Expr(
                    self.parse_maybe_assign(InFor::No, refd.as_deref_mut())?,
                ))
            };
            elts.push(elt);
        }
        Ok(elts)
    }

    /// acorn's `checkUnreserved`.
    pub(in crate::parser) fn check_unreserved(&self, id: &Ident) -> R<()> {
        let start = id.loc.start as usize;
        let name: &str = &id.name;
        if self.in_generator() && name == "yield" {
            return Err(self.raise(start, "Cannot use 'yield' as identifier inside a generator"));
        }
        if self.in_async() && name == "await" {
            return Err(self.raise(
                start,
                "Cannot use 'await' as identifier inside an async function",
            ));
        }
        if self.current_this_scope().flags & SCOPE_VAR == 0 && name == "arguments" {
            return Err(self.raise(start, "Cannot use 'arguments' in class field initializer"));
        }
        if self.in_class_static_block() && (name == "arguments" || name == "await") {
            return Err(self.raise(
                start,
                &format!("Cannot use {name} in class static initialization block"),
            ));
        }
        if TT::from_keyword(name).is_some() {
            return Err(self.raise(start, &format!("Unexpected keyword '{name}'")));
        }
        let reserved = if self.strict {
            matches!(
                name,
                "enum"
                    | "implements"
                    | "interface"
                    | "let"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
                    | "yield"
            )
        } else {
            name == "enum"
        };
        if reserved {
            if !self.in_async() && name == "await" {
                return Err(self.raise(
                    start,
                    "Cannot use keyword 'await' outside an async function",
                ));
            }
            return Err(self.raise(start, &format!("The keyword '{name}' is reserved")));
        }
        Ok(())
    }

    /// Parses an identifier; with `liberal`, keywords are accepted as names (property names).
    pub(in crate::parser) fn parse_ident(&mut self, liberal: bool) -> R<Ident> {
        let (start, start_loc) = (self.start, self.start_loc);
        let name = self.parse_ident_node()?;
        self.next(liberal)?;
        let id = Ident {
            name,
            loc: self.finish_loc(start, start_loc),
        };
        if !liberal {
            self.check_unreserved(&id)?;
            if &*id.name == "await" && self.await_ident_pos == 0 {
                self.await_ident_pos = start;
            }
        }
        Ok(id)
    }

    fn parse_ident_node(&mut self) -> R<Rc<str>> {
        if self.ty == TT::Name {
            return Ok(self.word_rc());
        }
        let Some(keyword) = self.ty.keyword() else {
            return Err(self.unexpected());
        };
        // `class` and `function` pushed a context that is never popped when the keyword is used as a name
        // (unless the previous token was a dot, whose context handling ignored the keyword).
        if (keyword == "class" || keyword == "function")
            && (self.last_tok_end != self.last_tok_start + 1
                || self.input[self.last_tok_start] != b'.' as u16)
        {
            self.context.pop();
        }
        self.ty = TT::Name;
        Ok(Rc::from(keyword))
    }

    pub(in crate::parser) fn parse_private_ident(&mut self) -> R<Ident> {
        let (start, start_loc) = (self.start, self.start_loc);
        if self.ty != TT::PrivateId {
            return Err(self.unexpected());
        }
        let name = self.word_rc();
        self.next(false)?;
        let id = Ident {
            name,
            loc: self.finish_loc(start, start_loc),
        };
        match self.private_name_stack.last_mut() {
            None => {
                return Err(self.raise(
                    start,
                    &format!(
                        "Private field '#{}' must be declared in an enclosing class",
                        id.name
                    ),
                ));
            }
            Some(scope) => scope.used.push((id.name.clone(), start)),
        }
        Ok(id)
    }

    pub(super) fn parse_yield(&mut self, for_init: InFor) -> R<Expr> {
        if self.yield_pos == 0 {
            self.yield_pos = self.start;
        }
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let (delegate, argument) = if self.ty == TT::Semi
            || self.can_insert_semicolon()
            || (self.ty != TT::Star && !self.ty.starts_expr())
        {
            (false, None)
        } else {
            let delegate = self.eat(TT::Star)?;
            (
                delegate,
                Some(Box::new(self.parse_maybe_assign(for_init, None)?)),
            )
        };
        Ok(Expr::Yield {
            argument,
            delegate,
            loc: self.finish_loc(start, start_loc),
        })
    }

    pub(super) fn parse_await(&mut self, for_init: InFor) -> R<Expr> {
        if self.await_pos == 0 {
            self.await_pos = self.start;
        }
        let (start, start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        let argument = self.parse_maybe_unary(None, true, false, for_init)?;
        Ok(Expr::Await {
            argument: Box::new(argument),
            loc: self.finish_loc(start, start_loc),
        })
    }

    /// Sets the `directive` of the leading string-literal expression statements.
    pub(in crate::parser) fn adapt_directive_prologue(&self, statements: &mut [Stmt]) {
        for stmt in statements {
            let Stmt::Expr {
                expr:
                    Expr::Lit(Lit {
                        value: LitValue::String(_),
                        loc: lit_loc,
                    }),
                directive,
                loc,
            } = stmt
            else {
                break;
            };
            let first = self.input[loc.start as usize];
            // Parenthesized strings are not directives.
            if first != b'"' as u16 && first != b'\'' as u16 {
                break;
            }
            let raw = &self.input[lit_loc.start as usize + 1..lit_loc.end as usize - 1];
            *directive = Some(Rc::from(String::from_utf16_lossy(raw)));
        }
    }
}

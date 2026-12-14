//! Object literals and object patterns: properties, property names, `__proto__` clashes, and methods.

use std::rc::Rc;

use super::{PropHash, utf16_eq};
use crate::ast::{
    AssignOp, Expr, Function, FunctionKind, Lit, LitValue, ObjectMember, Pat, PropKey, PropKind,
    Property,
};
use crate::parser::chars::has_line_break;
use crate::parser::node::InFor;
use crate::parser::state::{
    DestructuringErrors, Parser, R, SCOPE_DIRECT_SUPER, SCOPE_SUPER, function_flags,
};
use crate::parser::tokentype::TT;

impl Parser {
    fn is_async_prop(&self, key: &PropKey) -> bool {
        matches!(key, PropKey::Ident(id) if &*id.name == "async")
            && (matches!(
                self.ty,
                TT::Name | TT::Num | TT::String | TT::BracketL | TT::Star
            ) || self.ty.is_keyword())
            && !has_line_break(&self.input, self.last_tok_end, self.start)
    }

    /// Parses an object literal.
    pub(super) fn parse_obj_expr(&mut self, mut refd: Option<&mut DestructuringErrors>) -> R<Expr> {
        self.enter_depth()?;
        let (start, start_loc) = (self.start, self.start_loc);
        let mut first = true;
        let mut prop_hash = PropHash::default();
        let mut properties = Vec::new();
        self.next(false)?;
        while !self.eat(TT::BraceR)? {
            if !first {
                self.expect(TT::Comma)?;
                if self.after_trailing_comma(TT::BraceR, false)? {
                    break;
                }
            } else {
                first = false;
            }
            let prop = self.parse_property_expr(refd.as_deref_mut())?;
            self.check_prop_clash(&prop, &mut prop_hash, refd.as_deref_mut())?;
            properties.push(prop);
        }
        self.exit_depth();
        Ok(Expr::Object {
            properties,
            loc: self.finish_loc(start, start_loc),
        })
    }

    /// Parses an object binding pattern.
    pub(in crate::parser) fn parse_obj_pattern(&mut self) -> R<Pat> {
        let (start, start_loc) = (self.start, self.start_loc);
        let mut first = true;
        let mut properties = Vec::new();
        self.next(false)?;
        while !self.eat(TT::BraceR)? {
            if !first {
                self.expect(TT::Comma)?;
                if self.after_trailing_comma(TT::BraceR, false)? {
                    break;
                }
            } else {
                first = false;
            }
            properties.push(self.parse_property_pattern()?);
        }
        Ok(Pat::Object {
            properties,
            loc: self.finish_loc(start, start_loc),
        })
    }

    fn parse_property_pattern(&mut self) -> R<crate::ast::ObjectPatMember> {
        use crate::ast::{ObjectPatMember, ObjectPatProp};
        let (start, start_loc) = (self.start, self.start_loc);
        if self.eat(TT::Ellipsis)? {
            let argument = self.parse_ident(false)?;
            if self.ty == TT::Comma {
                return Err(self.raise(self.start, "Comma is not permitted after the rest element"));
            }
            return Ok(ObjectPatMember::Rest {
                argument: Box::new(Pat::Ident(argument)),
                loc: self.finish_loc(start, start_loc),
            });
        }
        let key = self.parse_property_name()?;
        let (value, shorthand) = if self.eat(TT::Colon)? {
            let (s, sl) = (self.start, self.start_loc);
            (self.parse_maybe_default(s, sl, None)?, false)
        } else if self.ty == TT::ParenL {
            return Err(self.unexpected());
        } else if let PropKey::Ident(id) = &key {
            self.check_unreserved(id)?;
            if &*id.name == "await" && self.await_ident_pos == 0 {
                self.await_ident_pos = start;
            }
            (
                self.parse_maybe_default(start, start_loc, Some(Pat::Ident(id.clone())))?,
                true,
            )
        } else {
            return Err(self.unexpected());
        };
        Ok(ObjectPatMember::Prop(ObjectPatProp {
            key,
            value,
            shorthand,
            loc: self.finish_loc(start, start_loc),
        }))
    }

    fn parse_property_expr(&mut self, refd: Option<&mut DestructuringErrors>) -> R<ObjectMember> {
        let (start, start_loc) = (self.start, self.start_loc);
        if self.eat(TT::Ellipsis)? {
            let mut refd = refd;
            let argument = self.parse_maybe_assign(InFor::No, refd.as_deref_mut())?;
            if self.ty == TT::Comma
                && let Some(r) = refd
                && r.trailing_comma < 0
            {
                r.trailing_comma = self.start as i64;
            }
            return Ok(ObjectMember::Spread {
                argument,
                loc: self.finish_loc(start, start_loc),
            });
        }
        // acorn only records the start when it may build an AssignmentPattern; otherwise it stays `undefined`
        // (which behaves like 0 where it leaks into `awaitIdentPos`).
        let shorthand_start = if refd.is_some() { start } else { 0 };
        let mut is_generator = self.eat(TT::Star)?;
        let contains_esc = self.contains_esc;
        let mut key = self.parse_property_name()?;
        let is_async = if !contains_esc && !is_generator && self.is_async_prop(&key) {
            is_generator = self.eat(TT::Star)?;
            key = self.parse_property_name()?;
            true
        } else {
            false
        };

        if (is_generator || is_async) && self.ty == TT::Colon {
            return Err(self.unexpected());
        }
        let mut method = false;
        let mut shorthand = false;
        let mut kind = PropKind::Init;
        let value;
        if self.eat(TT::Colon)? {
            value = self.parse_maybe_assign(InFor::No, refd)?;
        } else if self.ty == TT::ParenL {
            method = true;
            value = Expr::Function(self.parse_method(is_generator, is_async, false)?);
        } else if let Some(accessor) = match &key {
            PropKey::Ident(id)
                if !contains_esc
                    && (&*id.name == "get" || &*id.name == "set")
                    && !matches!(self.ty, TT::Comma | TT::BraceR | TT::Eq) =>
            {
                Some(if &*id.name == "get" {
                    PropKind::Get
                } else {
                    PropKind::Set
                })
            }
            _ => None,
        } {
            if is_generator || is_async {
                return Err(self.unexpected());
            }
            key = self.parse_property_name()?;
            let f = self.parse_method(false, false, false)?;
            let param_count = if accessor == PropKind::Get { 0 } else { 1 };
            if f.params.len() != param_count {
                let msg = if accessor == PropKind::Get {
                    "getter should have no params"
                } else {
                    "setter should have exactly one param"
                };
                return Err(self.raise(f.loc.start as usize, msg));
            } else if accessor == PropKind::Set
                && let Pat::Rest { loc, .. } = &f.params[0]
            {
                return Err(self.raise(loc.start as usize, "Setter cannot use rest params"));
            }
            kind = accessor;
            value = Expr::Function(f);
        } else if let PropKey::Ident(id) = &key {
            if is_generator || is_async {
                return Err(self.unexpected());
            }
            let id = id.clone();
            self.check_unreserved(&id)?;
            if &*id.name == "await" && self.await_ident_pos == 0 {
                self.await_ident_pos = shorthand_start;
            }
            match refd {
                Some(r) if self.ty == TT::Eq => {
                    if r.shorthand_assign < 0 {
                        r.shorthand_assign = self.start as i64;
                    }
                    self.next(false)?;
                    let right = self.parse_maybe_assign(InFor::No, None)?;
                    // Stands for acorn's AssignmentPattern; always rejected unless the object becomes a pattern.
                    value = Expr::Assign {
                        op: AssignOp::Assign,
                        left: Box::new(Pat::Ident(id)),
                        right: Box::new(right),
                        loc: self.finish_loc(start, start_loc),
                    };
                }
                _ => value = Expr::Ident(id),
            }
            shorthand = true;
        } else {
            return Err(self.unexpected());
        }
        Ok(ObjectMember::Prop(Property {
            key,
            value,
            kind,
            method,
            shorthand,
            loc: self.finish_loc(start, start_loc),
        }))
    }

    /// acorn's `checkPropClash` (only `__proto__` duplicates matter since ES2015).
    fn check_prop_clash(
        &mut self,
        prop: &ObjectMember,
        prop_hash: &mut PropHash,
        refd: Option<&mut DestructuringErrors>,
    ) -> R<()> {
        let ObjectMember::Prop(prop) = prop else {
            return Ok(());
        };
        if prop.method || prop.shorthand {
            return Ok(());
        }
        let is_proto = match &prop.key {
            PropKey::Ident(id) => &*id.name == "__proto__",
            PropKey::Lit(Lit {
                value: LitValue::String(s),
                ..
            }) => utf16_eq(s, "__proto__"),
            _ => false,
        };
        if is_proto && prop.kind == PropKind::Init {
            if prop_hash.proto {
                let key_start = prop.key.loc().start as usize;
                match refd {
                    Some(r) => {
                        if r.double_proto < 0 {
                            r.double_proto = key_start as i64;
                        }
                    }
                    None => return Err(self.raise(key_start, "Redefinition of __proto__ property")),
                }
            }
            prop_hash.proto = true;
        }
        Ok(())
    }

    /// Parses a property name: an identifier (keywords allowed), a string or number literal, or `[expr]`.
    pub(in crate::parser) fn parse_property_name(&mut self) -> R<PropKey> {
        if self.eat(TT::BracketL)? {
            let key = self.parse_maybe_assign(InFor::No, None)?;
            self.expect(TT::BracketR)?;
            return Ok(PropKey::Computed(Box::new(key)));
        }
        if self.ty == TT::Num || self.ty == TT::String {
            return Ok(PropKey::Lit(self.parse_literal()?));
        }
        Ok(PropKey::Ident(self.parse_ident(true)?))
    }

    /// Parses an object or class method (from its parameter list).
    pub(in crate::parser) fn parse_method(
        &mut self,
        is_generator: bool,
        is_async: bool,
        allow_direct_super: bool,
    ) -> R<Rc<Function>> {
        let (start, start_loc) = (self.start, self.start_loc);
        let (old_yield, old_await, old_await_ident) =
            (self.yield_pos, self.await_pos, self.await_ident_pos);
        self.yield_pos = 0;
        self.await_pos = 0;
        self.await_ident_pos = 0;
        let flags = function_flags(is_async, is_generator)
            | SCOPE_SUPER
            | if allow_direct_super {
                SCOPE_DIRECT_SUPER
            } else {
                0
            };
        self.enter_scope(flags);
        self.expect(TT::ParenL)?;
        let params = self.parse_params()?;
        self.check_yield_await_in_default_params()?;
        let body = self.parse_function_body(&params, None, start, false, true, InFor::No)?;
        self.yield_pos = old_yield;
        self.await_pos = old_await;
        self.await_ident_pos = old_await_ident;
        Ok(Rc::new(Function {
            kind: FunctionKind::Expression,
            id: None,
            params,
            body,
            is_async,
            is_generator,
            loc: self.finish_loc(start, start_loc),
        }))
    }
}

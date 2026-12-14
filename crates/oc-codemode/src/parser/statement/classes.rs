//! Class declarations and expressions: elements, private names, and static blocks (kept as unsupported nodes).

use std::rc::Rc;

use crate::ast::{
    Block, Class, ClassElement as AstClassElement, Expr, Ident, Pat, PropKey, PropKind,
};
use crate::parser::expression::key_is;
use crate::parser::node::{ClassElement, InFor};
use crate::parser::state::{
    BIND_LEXICAL, Parser, Pos, PrivateNameScope, R, SCOPE_CLASS_FIELD_INIT,
    SCOPE_CLASS_STATIC_BLOCK, SCOPE_SUPER,
};
use crate::parser::tokentype::TT;

impl Parser {
    /// Parses a class declaration (`is_statement`) or expression; the caller builds the node. `nullable_id` is
    /// acorn's `"nullableID"` (`export default class {}`): a declaration whose name may be left out. The class id is
    /// left in [`Parser::last_class_id`].
    pub(in crate::parser) fn parse_class(&mut self, is_statement: bool) -> R<Rc<Class>> {
        self.parse_class_with(is_statement, false)
    }

    pub(in crate::parser) fn parse_class_with(
        &mut self,
        is_statement: bool,
        nullable_id: bool,
    ) -> R<Rc<Class>> {
        let (class_start, class_start_loc) = (self.start, self.start_loc);
        self.next(false)?;
        // A class definition is always strict mode code.
        let old_strict = self.strict;
        self.strict = true;

        let mut class_id = None;
        if self.ty == TT::Name {
            let id = self.parse_ident(false)?;
            if is_statement {
                self.check_lval_ident(&id, BIND_LEXICAL, None)?;
            }
            class_id = Some(id);
        } else if is_statement && !nullable_id {
            return Err(self.unexpected());
        }
        let super_class = if self.eat(TT::Extends)? {
            Some(Box::new(self.parse_expr_subscripts(None, InFor::No)?))
        } else {
            None
        };
        self.private_name_stack.push(PrivateNameScope::default());
        let (body_start, body_start_loc) = (self.start, self.start_loc);
        self.expect(TT::BraceL)?;
        let mut had_constructor = false;
        let mut elements = Vec::new();
        while self.ty != TT::BraceR {
            let Some(element) = self.parse_class_element(super_class.is_some())? else {
                continue;
            };
            if element.is_method && element.kind == "constructor" {
                if had_constructor {
                    return Err(
                        self.raise(element.start, "Duplicate constructor in the same class")
                    );
                }
                had_constructor = true;
            } else if let Some(PropKey::Private(key)) = &element.key
                && self.is_private_name_conflicted(&element, key)
            {
                return Err(self.raise(
                    key.loc.start as usize,
                    &format!("Identifier '#{}' has already been declared", key.name),
                ));
            }
            elements.push(AstClassElement {
                key: element.key,
                value: element.function.map(Expr::Function).or(element.value),
                is_static: element.is_static,
                is_method: element.is_method,
                is_constructor: element.is_constructor,
                kind: match element.kind {
                    "get" => PropKind::Get,
                    "set" => PropKind::Set,
                    _ => PropKind::Init,
                },
                static_block: element.static_block,
                loc: element.loc,
            });
        }
        self.strict = old_strict;
        self.next(false)?;
        self.exit_class_body()?;
        self.last_class_id = class_id.clone();
        let body_loc = self.finish_loc(body_start, body_start_loc);
        let loc = self.finish_loc(class_start, class_start_loc);
        Ok(Rc::new(Class {
            id: class_id,
            super_class,
            elements,
            body_loc,
            loc,
        }))
    }

    fn is_private_name_conflicted(&mut self, element: &ClassElement, key: &Ident) -> bool {
        let declared = &mut self
            .private_name_stack
            .last_mut()
            .expect("class body")
            .declared;
        let next: &'static str =
            if element.is_method && (element.kind == "get" || element.kind == "set") {
                match (element.is_static, element.kind) {
                    (true, "get") => "sget",
                    (true, _) => "sset",
                    (false, "get") => "iget",
                    (false, _) => "iset",
                }
            } else {
                "true"
            };
        let curr = declared.get(&key.name).copied();
        match (curr, next) {
            (Some("iget"), "iset")
            | (Some("iset"), "iget")
            | (Some("sget"), "sset")
            | (Some("sset"), "sget") => {
                declared.insert(key.name.clone(), "true");
                false
            }
            (None, _) => {
                declared.insert(key.name.clone(), next);
                false
            }
            _ => true,
        }
    }

    fn exit_class_body(&mut self) -> R<()> {
        let scope = self.private_name_stack.pop().expect("class body");
        for (name, start) in scope.used {
            if !scope.declared.contains_key(&name) {
                match self.private_name_stack.last_mut() {
                    Some(parent) => parent.used.push((name, start)),
                    None => {
                        return Err(self.raise(
                            start,
                            &format!(
                                "Private field '#{name}' must be declared in an enclosing class"
                            ),
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn is_class_element_name_start(&self) -> bool {
        matches!(
            self.ty,
            TT::Name | TT::PrivateId | TT::Num | TT::String | TT::BracketL
        ) || self.ty.is_keyword()
    }

    fn parse_class_element(&mut self, constructor_allows_super: bool) -> R<Option<ClassElement>> {
        if self.eat(TT::Semi)? {
            return Ok(None);
        }
        let (start, start_loc) = (self.start, self.start_loc);
        let mut key_name: Option<&'static str> = None;
        let mut is_generator = false;
        let mut is_async = false;
        let mut kind: &'static str = "method";
        let mut is_static = false;

        if self.eat_contextual("static")? {
            // A static initialization block.
            if self.eat(TT::BraceL)? {
                let block = self.parse_class_static_block(start, start_loc)?;
                let loc = self.finish_loc(start, start_loc);
                return Ok(Some(ClassElement {
                    is_method: false,
                    kind: "",
                    is_static: true,
                    start,
                    key: None,
                    value: None,
                    function: None,
                    is_constructor: false,
                    static_block: Some(block),
                    loc,
                }));
            }
            if self.is_class_element_name_start() || self.ty == TT::Star {
                is_static = true;
            } else {
                key_name = Some("static");
            }
        }
        if key_name.is_none() && self.eat_contextual("async")? {
            if (self.is_class_element_name_start() || self.ty == TT::Star)
                && !self.can_insert_semicolon()
            {
                is_async = true;
            } else {
                key_name = Some("async");
            }
        }
        if key_name.is_none() && self.eat(TT::Star)? {
            is_generator = true;
        }
        if key_name.is_none() && !is_async && !is_generator {
            let last_value = match self.word_value() {
                Some("get") => "get",
                Some("set") => "set",
                _ => "",
            };
            if self.eat_contextual("get")? || self.eat_contextual("set")? {
                if self.is_class_element_name_start() {
                    kind = last_value;
                } else {
                    key_name = Some(last_value);
                }
            }
        }

        // The element name.
        let key = self.parse_class_element_key(key_name)?;
        let key_start = key.loc().start as usize;
        let computed = matches!(key, PropKey::Computed(_));

        // The element value.
        if self.ty == TT::ParenL || kind != "method" || is_generator || is_async {
            self.parse_class_method(
                key,
                key_start,
                computed,
                kind,
                is_static,
                is_generator,
                is_async,
                constructor_allows_super,
                start,
                start_loc,
            )
        } else {
            self.parse_class_field(key, key_start, is_static, start, start_loc)
        }
    }

    fn parse_class_element_key(&mut self, key_name: Option<&'static str>) -> R<PropKey> {
        Ok(if let Some(name) = key_name {
            // `async`, `get`, `set` or `static` were not modifiers: the last token is the name.
            PropKey::Ident(Ident {
                name: Rc::from(name),
                loc: self.loc(
                    self.last_tok_start,
                    self.last_tok_start_loc,
                    self.last_tok_end,
                ),
            })
        } else if self.ty == TT::PrivateId {
            if self.word_value() == Some("constructor") {
                return Err(self.raise(
                    self.start,
                    "Classes can't have an element named '#constructor'",
                ));
            }
            PropKey::Private(self.parse_private_ident()?)
        } else {
            self.parse_property_name()?
        })
    }

    // reason: many independent inputs; kept as a flat parameter list like its callers.
    #[allow(clippy::too_many_arguments)]
    fn parse_class_method(
        &mut self,
        key: PropKey,
        key_start: usize,
        computed: bool,
        kind: &'static str,
        is_static: bool,
        is_generator: bool,
        is_async: bool,
        constructor_allows_super: bool,
        start: usize,
        start_loc: Pos,
    ) -> R<Option<ClassElement>> {
        let is_constructor = !is_static && !computed && key_is(&key, "constructor");
        let allows_direct_super = is_constructor && constructor_allows_super;
        if is_constructor && kind != "method" {
            return Err(self.raise(key_start, "Constructor can't have get/set modifier"));
        }
        let kind = if is_constructor { "constructor" } else { kind };
        if kind == "constructor" {
            if is_generator {
                return Err(self.raise(key_start, "Constructor can't be a generator"));
            }
            if is_async {
                return Err(self.raise(key_start, "Constructor can't be an async method"));
            }
        } else if is_static && key_is(&key, "prototype") {
            return Err(self.raise(
                key_start,
                "Classes may not have a static property named prototype",
            ));
        }
        let value = self.parse_method(is_generator, is_async, allows_direct_super)?;
        if kind == "get" && !value.params.is_empty() {
            return Err(self.raise(value.loc.start as usize, "getter should have no params"));
        }
        if kind == "set" && value.params.len() != 1 {
            return Err(self.raise(
                value.loc.start as usize,
                "setter should have exactly one param",
            ));
        }
        if kind == "set"
            && let Pat::Rest { loc, .. } = &value.params[0]
        {
            return Err(self.raise(loc.start as usize, "Setter cannot use rest params"));
        }
        let loc = self.finish_loc(start, start_loc);
        Ok(Some(ClassElement {
            is_method: true,
            kind,
            is_static,
            start,
            key: Some(key),
            value: None,
            function: Some(value),
            is_constructor: kind == "constructor",
            static_block: None,
            loc,
        }))
    }

    fn parse_class_field(
        &mut self,
        key: PropKey,
        key_start: usize,
        is_static: bool,
        start: usize,
        start_loc: Pos,
    ) -> R<Option<ClassElement>> {
        if key_is(&key, "constructor") {
            return Err(self.raise(key_start, "Classes can't have a field named 'constructor'"));
        } else if is_static && key_is(&key, "prototype") {
            return Err(self.raise(
                key_start,
                "Classes can't have a static field named 'prototype'",
            ));
        }
        let value = if self.eat(TT::Eq)? {
            // A separate scope, so that `arguments` in the initializer is an error.
            self.enter_scope(SCOPE_CLASS_FIELD_INIT | SCOPE_SUPER);
            let value = self.parse_maybe_assign(InFor::No, None)?;
            self.exit_scope();
            Some(value)
        } else {
            None
        };
        self.semicolon()?;
        let loc = self.finish_loc(start, start_loc);
        Ok(Some(ClassElement {
            is_method: false,
            kind: "field",
            is_static,
            start,
            key: Some(key),
            value,
            function: None,
            is_constructor: false,
            static_block: None,
            loc,
        }))
    }

    fn parse_class_static_block(&mut self, start: usize, start_loc: Pos) -> R<Block> {
        let old_labels = std::mem::take(&mut self.labels);
        self.enter_scope(SCOPE_CLASS_STATIC_BLOCK | SCOPE_SUPER);
        let mut body = Vec::new();
        while self.ty != TT::BraceR {
            body.push(self.parse_statement(None, false)?);
        }
        self.next(false)?;
        let loc = self.finish_loc(start, start_loc);
        self.exit_scope();
        self.labels = old_labels;
        Ok(Block { body, loc })
    }
}

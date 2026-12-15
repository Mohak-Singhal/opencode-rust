//! Parser lookahead checks and scope helpers (split from `state` for
//! size; a second `impl Parser` block in a child module).

use std::rc::Rc;

use super::super::chars::{
    has_line_break, is_identifier_char, is_identifier_start, skip_white_space,
};

use super::{
    BIND_FUNCTION, BIND_LEXICAL, BIND_SIMPLE_CATCH, Parser, R, SCOPE_ARROW, SCOPE_ASYNC,
    SCOPE_CLASS_FIELD_INIT, SCOPE_CLASS_STATIC_BLOCK, SCOPE_DIRECT_SUPER, SCOPE_FUNCTION,
    SCOPE_GENERATOR, SCOPE_SIMPLE_CATCH, SCOPE_SUPER, SCOPE_TOP, SCOPE_VAR, Scope,
    match_string_literal,
};

impl Parser {
    /// acorn's `strictDirective(start)`.
    pub(in super::super) fn strict_directive(&self, mut start: usize) -> bool {
        let s = &self.input;
        loop {
            start = skip_white_space(s, start);
            // literal = /^(?:'((?:\\[^]|[^'\\])*?)'|"((?:\\[^]|[^"\\])*?)")/
            let Some((content_start, content_end, match_end)) = match_string_literal(s, start)
            else {
                return false;
            };
            if &s[content_start..content_end]
                == "use strict".encode_utf16().collect::<Vec<_>>().as_slice()
            {
                let space_start = match_end;
                let end = skip_white_space(s, space_start);
                let next = s.get(end).copied().map(|c| c as u32);
                if next == Some(b';' as u32) || next == Some(b'}' as u32) {
                    return true;
                }
                if !has_line_break(s, space_start, end) {
                    return false;
                }
                let starts_operator = match next {
                    Some(c) => "(`.[+-/*%<>=,?^&".encode_utf16().any(|x| x as u32 == c),
                    None => false,
                };
                let not_eq =
                    next == Some(b'!' as u32) && s.get(end + 1).copied() == Some(b'=' as u16);
                return !(starts_operator || not_eq);
            }
            start = match_end;
            start = skip_white_space(s, start);
            if s.get(start).copied() == Some(b';' as u16) {
                start += 1;
            }
        }
    }

    /// acorn's `isLet(context)`.
    pub(in super::super) fn is_let(&self, context: Option<&str>) -> bool {
        if !self.is_contextual("let") {
            return false;
        }
        let next = skip_white_space(&self.input, self.pos);
        let mut next_ch = self.cc(next);
        if next_ch == 91 || next_ch == 92 {
            return true;
        }
        if context.is_some() {
            return false;
        }
        if next_ch == 123 || (next_ch > 0xd7ff && next_ch < 0xdc00) {
            return true;
        }
        if is_identifier_start(next_ch, true) {
            let mut pos = next + 1;
            loop {
                next_ch = self.cc(pos);
                if !is_identifier_char(next_ch, true) {
                    break;
                }
                pos += 1;
            }
            if next_ch == 92 || (next_ch > 0xd7ff && next_ch < 0xdc00) {
                return true;
            }
            let ident = &self.input[next..pos];
            let is_rel = ident == [b'i' as u16, b'n' as u16]
                || ident == "instanceof".encode_utf16().collect::<Vec<_>>().as_slice();
            if !is_rel {
                return true;
            }
        }
        false
    }

    /// acorn's `isAsyncFunction()`.
    pub(in super::super) fn is_async_function(&self) -> bool {
        if !self.is_contextual("async") {
            return false;
        }
        let next = skip_white_space(&self.input, self.pos);
        if has_line_break(&self.input, self.pos, next) {
            return false;
        }
        if !self.slice_eq(next, "function") {
            return false;
        }
        if next + 8 == self.input.len() {
            return true;
        }
        let after = self.cc(next + 8);
        !(is_identifier_char(after, true) || (after > 0xd7ff && after < 0xdc00))
    }

    pub(in super::super) fn slice_eq(&self, at: usize, s: &str) -> bool {
        s.encode_utf16()
            .enumerate()
            .all(|(i, c)| self.input.get(at + i) == Some(&c))
    }

    /// acorn's `isUsingKeyword(isAwaitUsing, isFor)`.
    pub(in super::super) fn is_using_keyword(&self, is_await_using: bool, is_for: bool) -> bool {
        if !self.is_contextual(if is_await_using { "await" } else { "using" }) {
            return false;
        }
        let next = skip_white_space(&self.input, self.pos);
        if has_line_break(&self.input, self.pos, next) {
            return false;
        }
        if is_await_using {
            let await_end_pos = next + 5;
            if !self.slice_eq(next, "using") || await_end_pos == self.input.len() {
                return false;
            }
            let after = self.cc(await_end_pos);
            if is_identifier_char(after, true) || (after > 0xd7ff && after < 0xdc00) {
                return false;
            }
            let skip_end = skip_white_space(&self.input, await_end_pos);
            if has_line_break(&self.input, await_end_pos, skip_end) {
                return false;
            }
        }
        if is_for {
            let of_end_pos = next + 2;
            if self.slice_eq(next, "of") {
                if of_end_pos == self.input.len() {
                    return false;
                }
                let after = self.cc(of_end_pos);
                if !is_identifier_char(after, true) && !(after > 0xd7ff && after < 0xdc00) {
                    return false;
                }
            }
        }
        let ch = self.cc(next);
        is_identifier_start(ch, true) || ch == 92
    }

    pub(in super::super) fn is_await_using(&self, is_for: bool) -> bool {
        self.is_using_keyword(true, is_for)
    }

    pub(in super::super) fn is_using(&self, is_for: bool) -> bool {
        self.is_using_keyword(false, is_for)
    }

    // ## Scope

    pub(in super::super) fn enter_scope(&mut self, flags: u32) {
        self.scope_stack.push(Scope {
            flags,
            ..Default::default()
        });
    }

    pub(in super::super) fn exit_scope(&mut self) {
        self.scope_stack.pop();
    }

    pub(in super::super) fn treat_functions_as_var_in_scope(scope: &Scope) -> bool {
        (scope.flags & SCOPE_FUNCTION) != 0 || (scope.flags & SCOPE_TOP) != 0
    }

    pub(in super::super) fn treat_functions_as_var(&self) -> bool {
        Self::treat_functions_as_var_in_scope(self.current_scope())
    }

    pub(in super::super) fn current_scope(&self) -> &Scope {
        self.scope_stack.last().expect("scope stack is never empty")
    }

    pub(in super::super) fn current_var_scope(&self) -> &Scope {
        self.scope_stack
            .iter()
            .rev()
            .find(|s| {
                s.flags & (SCOPE_VAR | SCOPE_CLASS_FIELD_INIT | SCOPE_CLASS_STATIC_BLOCK) != 0
            })
            .expect("top scope is a var scope")
    }

    pub(in super::super) fn current_this_scope(&self) -> &Scope {
        self.scope_stack
            .iter()
            .rev()
            .find(|s| {
                s.flags & (SCOPE_VAR | SCOPE_CLASS_FIELD_INIT | SCOPE_CLASS_STATIC_BLOCK) != 0
                    && s.flags & SCOPE_ARROW == 0
            })
            .expect("top scope is a this scope")
    }

    pub(in super::super) fn in_generator(&self) -> bool {
        self.current_var_scope().flags & SCOPE_GENERATOR > 0
    }

    pub(in super::super) fn in_async(&self) -> bool {
        self.current_var_scope().flags & SCOPE_ASYNC > 0
    }

    pub(in super::super) fn can_await(&self) -> bool {
        for scope in self.scope_stack.iter().rev() {
            let flags = scope.flags;
            if flags & (SCOPE_CLASS_STATIC_BLOCK | SCOPE_CLASS_FIELD_INIT) != 0 {
                return false;
            }
            if flags & SCOPE_FUNCTION != 0 {
                return flags & SCOPE_ASYNC > 0;
            }
        }
        // allowAwaitOutsideFunction
        true
    }

    pub(in super::super) fn allow_super(&self) -> bool {
        self.current_this_scope().flags & SCOPE_SUPER > 0
    }

    pub(in super::super) fn allow_direct_super(&self) -> bool {
        self.current_this_scope().flags & SCOPE_DIRECT_SUPER > 0
    }

    pub(in super::super) fn allow_new_dot_target(&self) -> bool {
        for scope in self.scope_stack.iter().rev() {
            let flags = scope.flags;
            if flags & (SCOPE_CLASS_STATIC_BLOCK | SCOPE_CLASS_FIELD_INIT) != 0
                || (flags & SCOPE_FUNCTION != 0 && flags & SCOPE_ARROW == 0)
            {
                return true;
            }
        }
        false
    }

    pub(in super::super) fn in_class_static_block(&self) -> bool {
        self.current_var_scope().flags & SCOPE_CLASS_STATIC_BLOCK > 0
    }

    pub(in super::super) fn declare_name(
        &mut self,
        name: &Rc<str>,
        binding_type: u8,
        pos: usize,
    ) -> R<()> {
        let mut redeclared = false;
        if binding_type == BIND_LEXICAL {
            let scope = self.scope_stack.last_mut().expect("scope");
            redeclared = scope.lexical.contains(name)
                || scope.functions.contains(name)
                || scope.var.contains(name);
            scope.lexical.push(name.clone());
        } else if binding_type == BIND_SIMPLE_CATCH {
            let scope = self.scope_stack.last_mut().expect("scope");
            scope.lexical.push(name.clone());
        } else if binding_type == BIND_FUNCTION {
            let treat = self.treat_functions_as_var();
            let scope = self.scope_stack.last_mut().expect("scope");
            redeclared = if treat {
                scope.lexical.contains(name)
            } else {
                scope.lexical.contains(name) || scope.var.contains(name)
            };
            scope.functions.push(name.clone());
        } else {
            for i in (0..self.scope_stack.len()).rev() {
                let scope = &self.scope_stack[i];
                if (scope.lexical.contains(name)
                    && !(scope.flags & SCOPE_SIMPLE_CATCH != 0
                        && scope.lexical.first() == Some(name)))
                    || (!Self::treat_functions_as_var_in_scope(scope)
                        && scope.functions.contains(name))
                {
                    redeclared = true;
                    break;
                }
                let scope = &mut self.scope_stack[i];
                scope.var.push(name.clone());
                if scope.flags & SCOPE_VAR != 0 {
                    break;
                }
            }
        }
        if redeclared {
            return Err(self.raise(
                pos,
                &format!("Identifier '{name}' has already been declared"),
            ));
        }
        Ok(())
    }
}

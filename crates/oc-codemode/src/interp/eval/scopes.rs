//! Binding declaration, lookup and hoisting, program bodies, and module imports.

use std::rc::Rc;

use super::analysis::{collect_var_names, pattern_names};
use super::{Completion, Frame, is_thenable, lit_string};
use crate::ast::{Expr, ImportDecl, ImportSpec, Loc, Pat, Program, Stmt, VarKind};
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{
    JsResult, Thrown, locate, reference_error_at, syntax_error, type_error_at,
};
use crate::interp::{Binding, Env, new_env};
use crate::value::{PropKey, Value};

impl Frame {
    pub(super) fn reserve(
        &self,
        env: &Env,
        name: &Rc<str>,
        mutable: bool,
        node: Loc,
    ) -> JsResult<()> {
        if env.has_own(name) {
            return Err(type_error_at(
                format!("Identifier '{name}' has already been declared."),
                node,
            ));
        }
        env.set_binding(
            name.clone(),
            Binding {
                mutable,
                value: Value::Undefined,
                initialized: false,
            },
        );
        Ok(())
    }

    pub(super) fn initialize(
        &self,
        env: &Env,
        name: &Rc<str>,
        value: Value,
        node: Loc,
    ) -> JsResult<()> {
        let mut vars = env.vars.borrow_mut();
        match vars.get_mut(name) {
            Some(b) if !b.initialized => {
                b.value = value;
                b.initialized = true;
                Ok(())
            }
            _ => Err(type_error_at(
                format!("Identifier '{name}' has not been reserved for initialization."),
                node,
            )),
        }
    }

    pub(super) fn declare(
        &self,
        env: &Env,
        name: &Rc<str>,
        value: Value,
        mutable: bool,
        node: Loc,
    ) -> JsResult<()> {
        if env.has_own(name) {
            return Err(type_error_at(
                format!("Identifier '{name}' has already been declared."),
                node,
            ));
        }
        env.set_binding(
            name.clone(),
            Binding {
                mutable,
                value,
                initialized: true,
            },
        );
        Ok(())
    }

    pub(super) fn lookup(&self, env: &Env, name: &str, node: Loc) -> JsResult<Value> {
        let Some(scope) = env.lookup(name) else {
            return Err(reference_error_at(
                format!("Unknown identifier '{name}'."),
                node,
            ));
        };
        let vars = scope.vars.borrow();
        let b = vars
            .get(name)
            .expect("the scope was found because it holds this name");
        if !b.initialized {
            return Err(reference_error_at(
                format!("Cannot access '{name}' before initialization."),
                node,
            ));
        }
        Ok(b.value.clone())
    }

    pub(super) fn assign_var(
        &self,
        env: &Env,
        name: &str,
        value: Value,
        node: Loc,
    ) -> JsResult<Value> {
        let Some(scope) = env.lookup(name) else {
            return Err(reference_error_at(
                format!("Unknown identifier '{name}'."),
                node,
            ));
        };
        let mut vars = scope.vars.borrow_mut();
        let b = vars
            .get_mut(name)
            .expect("the scope was found because it holds this name");
        if !b.initialized {
            return Err(reference_error_at(
                format!("Cannot access '{name}' before initialization."),
                node,
            ));
        }
        if !b.mutable {
            return Err(type_error_at(
                format!("Cannot assign to constant '{name}'."),
                node,
            ));
        }
        b.value = value.clone();
        Ok(value)
    }

    pub(super) fn hoist_functions(&self, env: &Env, statements: &[Stmt]) {
        for s in statements {
            if let Stmt::FunctionDecl(f) = s {
                let name =
                    f.id.as_ref()
                        .map(|i| i.name.clone())
                        .unwrap_or_else(|| Rc::from(""));
                let value = self.create_function(env, f, None);
                env.set_binding(
                    name,
                    Binding {
                        mutable: true,
                        value,
                        initialized: true,
                    },
                );
            }
        }
    }

    pub(super) fn hoist_vars(&self, env: &Env, statements: &[Stmt], parameters: Option<&Env>) {
        let key = statements.as_ptr() as usize;
        let cached = self.rt.var_names.borrow().get(&key).cloned();
        let names = match cached {
            Some(n) => n,
            None => {
                let mut out = Vec::new();
                for s in statements {
                    collect_var_names(s, &mut out);
                }
                let names = Rc::new(out);
                self.rt.var_names.borrow_mut().insert(key, names.clone());
                names
            }
        };
        for name in names.iter() {
            if env.has_own(name) {
                continue;
            }
            let value = parameters
                .and_then(|p| p.vars.borrow().get(name).map(|b| b.value.clone()))
                .unwrap_or(Value::Undefined);
            env.set_binding(
                name.clone(),
                Binding {
                    mutable: true,
                    value,
                    initialized: true,
                },
            );
        }
    }

    pub(super) fn predeclare_lexical(&self, env: &Env, statements: &[Stmt]) -> JsResult<()> {
        for s in statements {
            if let Stmt::ClassDecl(c) = s {
                if let Some(id) = &c.id {
                    self.reserve(env, &id.name, false, c.loc)?;
                }
                continue;
            }
            let Stmt::VarDecl(d) = s else { continue };
            if d.kind == VarKind::Var {
                continue;
            }
            for decl in &d.declarations {
                for name in pattern_names(&decl.id) {
                    self.reserve(env, &name, d.kind != VarKind::Const, decl.loc)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn predeclare_pattern(
        &self,
        env: &Env,
        pattern: &Pat,
        mutable: bool,
        node: Loc,
    ) -> JsResult<()> {
        for name in pattern_names(pattern) {
            self.reserve(env, &name, mutable, node)?;
        }
        Ok(())
    }

    // ---- program ----

    pub async fn run(&self, global: &Env, program: &Program) -> JsResult<Value> {
        self.program.set(true);
        // Keep top-level declarations separate so they can shadow builtins.
        let env = new_env(Some(global));
        self.run_body(&env, program).await
    }

    /// REPL cell: like `run`, but declarations land directly in `env` (the persistent
    /// session scope) instead of a fresh child scope, so they survive across cells.
    pub async fn run_repl(&self, env: &Env, program: &Program) -> JsResult<Value> {
        self.program.set(true);
        self.run_body(env, program).await
    }

    async fn run_body(&self, env: &Env, program: &Program) -> JsResult<Value> {
        // Imports load before any code runs, as in a module.
        for statement in &program.body {
            if let Stmt::Import(node) = statement {
                self.bind_import(env, node)?;
            }
        }
        self.predeclare_lexical(env, &program.body)?;
        self.hoist_functions(env, &program.body);
        self.hoist_vars(env, &program.body, None);
        let mut value = Value::Undefined;
        let count = program.body.len();
        for (index, statement) in program.body.iter().enumerate() {
            if let Stmt::Import(_) = statement {
                continue;
            }
            if index == count - 1
                && let Stmt::Expr { expr, .. } = statement
            {
                value = self.eval(env, expr).await?;
                break;
            }
            match self.exec(env, statement).await? {
                Completion::Return(v) => {
                    value = v;
                    break;
                }
                Completion::Break(_) => {
                    return Err(type_error_at(
                        "Unexpected 'break' outside of a loop.",
                        statement.loc(),
                    ));
                }
                Completion::Continue(_) => {
                    return Err(type_error_at(
                        "Unexpected 'continue' outside of a loop.",
                        statement.loc(),
                    ));
                }
                Completion::Normal => {}
            }
        }
        // The implicit async body adopts returned promises before copy-out.
        if is_thenable(&value) {
            self.await_value(value, None).await
        } else {
            Ok(value)
        }
    }

    fn bind_import(&self, env: &Env, node: &ImportDecl) -> JsResult<()> {
        let specifier = lit_string(&node.source);
        if node.specifiers.is_empty() {
            super::super::modules::module(&self.rt, &specifier, Some(node.loc))?;
        }
        for binding in &node.specifiers {
            let value = self.imported(binding, &specifier)?;
            let local = binding.local();
            self.declare(env, &local.name, value, false, binding.loc())?;
        }
        Ok(())
    }

    // A default import binds the module itself and a named import one of its properties, as Node imports CommonJS.
    fn imported(&self, binding: &ImportSpec, specifier: &str) -> JsResult<Value> {
        let site = Some(binding.loc());
        let (imported, loc) = match binding {
            ImportSpec::Default { loc, .. } => {
                return super::super::modules::module(&self.rt, specifier, Some(*loc));
            }
            ImportSpec::Namespace { .. } => {
                return Ok(Value::Object(super::super::modules::namespace(
                    &self.rt, specifier, site,
                )?));
            }
            ImportSpec::Named { imported, loc, .. } => (imported, *loc),
        };
        let namespace = super::super::modules::namespace(&self.rt, specifier, site)?;
        let name = imported.name();
        let key = PropKey::from(name.as_str());
        if !crate::object::has_own(&namespace, &key) {
            return Err(locate(
                syntax_error(format!("\"{specifier}\" has no export named \"{name}\".")),
                Some(loc),
            ));
        }
        crate::object::get_own(&namespace, &key)
    }

    // A module that fails to load rejects the promise, as a failed dynamic import does.
    pub(super) async fn import_expr(
        &self,
        env: &Env,
        source: &Expr,
        options: &Option<Box<Expr>>,
        loc: Loc,
    ) -> JsResult<Value> {
        let value = self.eval(env, source).await?;
        let specifier = coerce_to_string(&value).to_rust();
        if let Some(options) = options {
            self.eval(env, options).await?;
        }
        let promise = super::super::promises::capability(&self.rt, Some(loc))?;
        match super::super::modules::namespace(&self.rt, &specifier, Some(loc)) {
            Ok(namespace) => promise.resolve(&self.rt, Value::Object(namespace)),
            Err(error @ Thrown::Pending(_)) => promise.reject(&self.rt, error),
            Err(other) => return Err(other),
        }
        Ok(Value::Object(promise.promise.clone()))
    }
}

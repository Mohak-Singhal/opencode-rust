//! Statement execution: blocks, control flow, loops, `try`, and variable declarations.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::analysis::pattern_names;
use super::{Completion, Frame, Labels, has_label, loop_exit, materialize_at};
use crate::ast::{
    Block, CatchClause, Expr, ForHead, ForInit, Loc, Pat, Stmt, SwitchCase, VarDecl, VarKind,
};
use crate::interp::errors::{
    JsResult, Thrown, invalid_data_at, locate, syntax_error, type_error_at, unsupported_syntax,
};
use crate::interp::iteration::builtin_cursor;
use crate::interp::{Env, iteration, new_env};
use crate::object;
use crate::value::{JsStr, PropKey, Value};

impl Frame {
    pub fn exec<'a>(
        &'a self,
        env: &'a Env,
        node: &'a Stmt,
    ) -> LocalBoxFuture<'a, JsResult<Completion>> {
        // Each arm is boxed on its own so a statement only allocates the state its kind needs.
        if let Err(e) = self.rt.interrupt.check() {
            return Box::pin(std::future::ready(Err(e)));
        }
        let ready = |r: JsResult<Completion>| -> LocalBoxFuture<'a, JsResult<Completion>> {
            Box::pin(std::future::ready(r))
        };
        match node {
            Stmt::Expr { expr, .. } => Box::pin(async move {
                self.eval(env, expr).await?;
                Ok(Completion::Normal)
            }),
            Stmt::VarDecl(d) => Box::pin(async move {
                self.var_decl(env, d).await?;
                Ok(Completion::Normal)
            }),
            Stmt::Return { argument, loc } => match argument {
                None => ready(Ok(Completion::Return(Value::Undefined))),
                Some(a) => Box::pin(async move {
                    let value = self.eval(env, a).await?;
                    // An async generator awaits what it returns, as it awaits what it yields.
                    if self.gen_async.get() && self.generator.borrow().is_some() {
                        return Ok(Completion::Return(
                            self.await_value(value, Some(*loc)).await?,
                        ));
                    }
                    Ok(Completion::Return(value))
                }),
            },
            Stmt::Block(b) => Box::pin(self.block(env, b)),
            Stmt::If {
                test,
                consequent,
                alternate,
                ..
            } => Box::pin(async move {
                if self.eval(env, test).await?.truthy() {
                    self.exec(env, consequent).await
                } else if let Some(a) = alternate {
                    self.exec(env, a).await
                } else {
                    Ok(Completion::Normal)
                }
            }),
            Stmt::Switch {
                discriminant,
                cases,
                ..
            } => Box::pin(self.switch(env, discriminant, cases)),
            Stmt::Labeled { .. } => Box::pin(self.labeled(env, node)),
            Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForOf { .. }
            | Stmt::ForIn { .. } => self.looping(env, node, None),
            Stmt::Break { label, .. } => ready(Ok(Completion::Break(
                label.as_ref().map(|l| l.name.clone()),
            ))),
            Stmt::Continue { label, .. } => ready(Ok(Completion::Continue(
                label.as_ref().map(|l| l.name.clone()),
            ))),
            Stmt::Throw { argument, .. } => Box::pin(async move {
                let value = self.eval(env, argument).await?;
                Err(Thrown::Value(value))
            }),
            Stmt::Try {
                block,
                handler,
                finalizer,
                ..
            } => Box::pin(self.try_stmt(env, block, handler, finalizer)),
            Stmt::Empty(_) | Stmt::FunctionDecl(_) => ready(Ok(Completion::Normal)),
            Stmt::ClassDecl(c) => Box::pin(async move {
                let value = self.class_value(env, c).await?;
                let Some(id) = &c.id else {
                    return Err(type_error_at("Class declaration requires a name.", c.loc));
                };
                self.initialize(env, &id.name, value, c.loc)?;
                Ok(Completion::Normal)
            }),
            // Upstream 2.3.0's VM compiles an import nested in the program's own blocks (outside any function) to
            // nothing: it binds and loads nothing. Inside a function it is still an error.
            Stmt::Import(_) if self.program.get() => ready(Ok(Completion::Normal)),
            Stmt::Import(i) => ready(Err(locate(
                syntax_error(
                    "An import declaration may only appear at the top level of the program.",
                ),
                Some(i.loc),
            ))),
            Stmt::Export(e) => ready(Err(unsupported_syntax(e.type_name(), e.loc()))),
            Stmt::Unsupported { kind, loc } => ready(Err(unsupported_syntax(kind, *loc))),
        }
    }

    pub(super) async fn block(&self, env: &Env, node: &Block) -> JsResult<Completion> {
        let env = new_env(Some(env));
        self.predeclare_lexical(&env, &node.body)?;
        self.hoist_functions(&env, &node.body);
        for s in &node.body {
            let result = self.exec(&env, s).await?;
            if !matches!(result, Completion::Normal) {
                return Ok(result);
            }
        }
        Ok(Completion::Normal)
    }

    async fn switch(
        &self,
        env: &Env,
        discriminant: &Expr,
        cases: &[SwitchCase],
    ) -> JsResult<Completion> {
        let value = self.eval(env, discriminant).await?;
        let env = new_env(Some(env));
        let statements: Vec<&Stmt> = cases.iter().flat_map(|c| c.consequent.iter()).collect();
        // Predeclare/hoist over the flattened case bodies.
        for s in &statements {
            self.predeclare_lexical(&env, std::slice::from_ref(*s))?;
        }
        for s in &statements {
            self.hoist_functions(&env, std::slice::from_ref(*s));
        }
        let mut default_index = None;
        let mut selected = None;
        for (index, case) in cases.iter().enumerate() {
            let Some(test) = &case.test else {
                default_index = Some(index);
                continue;
            };
            if self.eval(&env, test).await?.strict_equals(&value) {
                selected = Some(index);
                break;
            }
        }
        let Some(start) = selected.or(default_index) else {
            return Ok(Completion::Normal);
        };
        for case in &cases[start..] {
            for s in &case.consequent {
                match self.exec(&env, s).await? {
                    Completion::Break(None) => return Ok(Completion::Normal),
                    Completion::Normal => {}
                    other => return Ok(other),
                }
            }
        }
        Ok(Completion::Normal)
    }

    async fn labeled(&self, env: &Env, node: &Stmt) -> JsResult<Completion> {
        let mut labels: Vec<Rc<str>> = Vec::new();
        let mut body = node;
        while let Stmt::Labeled {
            label, body: inner, ..
        } = body
        {
            labels.push(label.name.clone());
            body = inner;
        }
        let labels = Some(Rc::new(labels));
        let result = match body {
            Stmt::While { .. }
            | Stmt::DoWhile { .. }
            | Stmt::For { .. }
            | Stmt::ForOf { .. }
            | Stmt::ForIn { .. } => self.looping(env, body, labels.clone()).await?,
            other => self.exec(env, other).await?,
        };
        Ok(match result {
            Completion::Break(Some(ref l)) if has_label(&labels, l) => Completion::Normal,
            other => other,
        })
    }

    fn looping<'a>(
        &'a self,
        env: &'a Env,
        node: &'a Stmt,
        labels: Labels,
    ) -> LocalBoxFuture<'a, JsResult<Completion>> {
        match node {
            Stmt::While { test, body, .. } => Box::pin(async move {
                while self.eval(env, test).await?.truthy() {
                    self.rt.interrupt.check()?;
                    if let Some(exit) = loop_exit(self.exec(env, body).await?, &labels) {
                        return Ok(exit);
                    }
                }
                Ok(Completion::Normal)
            }),
            Stmt::DoWhile { body, test, .. } => Box::pin(async move {
                loop {
                    self.rt.interrupt.check()?;
                    if let Some(exit) = loop_exit(self.exec(env, body).await?, &labels) {
                        return Ok(exit);
                    }
                    if !self.eval(env, test).await?.truthy() {
                        break;
                    }
                }
                Ok(Completion::Normal)
            }),
            Stmt::For {
                init,
                test,
                update,
                body,
                ..
            } => Box::pin(self.for_stmt(env, init, test, update, body, labels)),
            Stmt::ForOf {
                left,
                right,
                body,
                is_await,
                loc,
            } => Box::pin(self.for_of(env, left, right, body, *is_await, *loc, labels)),
            Stmt::ForIn {
                left,
                right,
                body,
                loc,
            } => Box::pin(self.for_in(env, left, right, body, *loc, labels)),
            _ => unreachable!(),
        }
    }

    async fn for_stmt(
        &self,
        env: &Env,
        init: &Option<ForInit>,
        test: &Option<Expr>,
        update: &Option<Expr>,
        body: &Stmt,
        labels: Labels,
    ) -> JsResult<Completion> {
        let parent = env;
        let mut env = new_env(Some(parent));
        let lexical = matches!(init, Some(ForInit::Var(d)) if d.kind != VarKind::Var);
        if let Some(ForInit::Var(d)) = init
            && lexical
        {
            for decl in &d.declarations {
                for name in pattern_names(&decl.id) {
                    self.reserve(&env, &name, d.kind != VarKind::Const, decl.loc)?;
                }
            }
        }
        match init {
            Some(ForInit::Var(d)) => self.var_decl(&env, d).await?,
            Some(ForInit::Expr(e)) => {
                self.eval(&env, e).await?;
            }
            None => {}
        }
        let per_iteration: Vec<Rc<str>> = if lexical {
            env.vars.borrow().keys().cloned().collect()
        } else {
            Vec::new()
        };
        let next_iteration = |current: &Env| -> Env {
            if per_iteration.is_empty() {
                return current.clone();
            }
            let fresh = new_env(Some(parent));
            {
                let vars = current.vars.borrow();
                let mut out = fresh.vars.borrow_mut();
                for name in &per_iteration {
                    if let Some(b) = vars.get(name) {
                        out.insert(name.clone(), b.clone());
                    }
                }
            }
            fresh
        };
        env = next_iteration(&env);
        loop {
            self.rt.interrupt.check()?;
            if let Some(t) = test
                && !self.eval(&env, t).await?.truthy()
            {
                break;
            }
            if let Some(exit) = loop_exit(self.exec(&env, body).await?, &labels) {
                return Ok(exit);
            }
            env = next_iteration(&env);
            if let Some(u) = update {
                self.eval(&env, u).await?;
            }
        }
        Ok(Completion::Normal)
    }

    fn loop_declaration<'a>(
        &self,
        left: &'a ForHead,
        statement: &str,
    ) -> JsResult<Option<(&'a Pat, bool, bool, Loc)>> {
        let ForHead::Var(d) = left else {
            return Ok(None);
        };
        if d.declarations.len() != 1 {
            return Err(type_error_at(
                format!("{statement} supports one declared binding."),
                d.loc,
            ));
        }
        Ok(Some((
            &d.declarations[0].id,
            d.kind != VarKind::Const,
            d.kind != VarKind::Var,
            d.loc,
        )))
    }

    // reason: many independent inputs; kept as a flat parameter list like its callers.
    #[allow(clippy::too_many_arguments)]
    async fn for_of(
        &self,
        env: &Env,
        left: &ForHead,
        right: &Expr,
        body: &Stmt,
        awaiting: bool,
        node: Loc,
        labels: Labels,
    ) -> JsResult<Completion> {
        let declared = self.loop_declaration(left, "for...of")?;
        let outer = if declared.map(|d| d.2).unwrap_or(false) {
            new_env(Some(env))
        } else {
            env.clone()
        };
        if let Some((pattern, mutable, true, loc)) = declared {
            self.predeclare_pattern(&outer, pattern, mutable, loc)?;
        }
        let right_value = self.eval(&outer, right).await?;
        let builtin = builtin_cursor(&self.rt, &right_value);
        let custom = if builtin.is_none() {
            iteration::custom_iterator(
                &self.rt,
                &right_value,
                Some(node),
                awaiting,
                self.site(Some(node)),
            )
            .await?
        } else {
            None
        };
        if custom.is_none() && builtin.is_none() {
            return Err(invalid_data_at(
                format!(
                    "{} requires an iterable value, received {}.",
                    if awaiting {
                        "for await...of"
                    } else {
                        "for...of"
                    },
                    super::super::describe_value(&right_value)
                ),
                node,
            ));
        }
        // `for await` over a synchronous iterator drives it through CreateAsyncFromSyncIterator, as JS does.
        let iterator = if awaiting && !custom.as_ref().is_some_and(|c| c.asynchronous) {
            Some(iteration::async_from_sync(
                &self.rt,
                builtin.clone(),
                custom.clone(),
                Some(node),
            ))
        } else {
            custom
        };
        let cursor = if iterator.is_none() { builtin } else { None };
        let assignment = match left {
            ForHead::Pat(p) => {
                if matches!(p, Pat::Rest { .. } | Pat::Assign { .. }) {
                    return Err(type_error_at("Unsupported for...of binding.", p.loc()));
                }
                Some(p)
            }
            ForHead::Var(_) => None,
        };
        let left_loc = match left {
            ForHead::Var(d) => d.loc,
            ForHead::Pat(p) => p.loc(),
        };
        let close = || async {
            match (&iterator, &cursor) {
                (Some(it), _) => {
                    iteration::close_iterator(&self.rt, it, Some(node), self.site(Some(node))).await
                }
                (None, Some(c)) => c.close().await,
                _ => Ok(()),
            }
        };
        loop {
            let step = match (&iterator, &cursor) {
                (Some(it), _) => {
                    iteration::next_iterator_result(&self.rt, it, Some(node), self.site(Some(node)))
                        .await?
                }
                (None, Some(c)) => c.next().await?,
                _ => unreachable!(),
            };
            if step.done {
                return Ok(Completion::Normal);
            }
            self.rt.interrupt.check()?;
            let result: JsResult<Completion> = async {
                let body_env;
                if let Some((pattern, mutable, lexical, _)) = declared {
                    if lexical {
                        body_env = new_env(Some(&outer));
                        self.predeclare_pattern(&body_env, pattern, mutable, left_loc)?;
                        self.declare_pattern(
                            &body_env,
                            pattern,
                            step.value.clone(),
                            mutable,
                            left_loc,
                            true,
                        )
                        .await?;
                    } else {
                        body_env = outer.clone();
                        self.assign_pattern(&body_env, pattern, step.value.clone(), left_loc)
                            .await?;
                    }
                } else {
                    body_env = outer.clone();
                    if let Some(p) = assignment {
                        self.assign_pattern(&body_env, p, step.value.clone(), left_loc)
                            .await?;
                    }
                }
                self.exec(&body_env, body).await
            }
            .await;
            match result {
                Err(Thrown::Interrupt) => return Err(Thrown::Interrupt),
                Err(e) => {
                    let closed = close().await;
                    if let (Err(ce), Thrown::GeneratorReturn(_)) = (&closed, &e) {
                        return Err(ce.clone());
                    }
                    return Err(e);
                }
                Ok(c) => {
                    if let Some(exit) = loop_exit(c, &labels) {
                        close().await?;
                        return Ok(exit);
                    }
                }
            }
        }
    }

    // for...in over null/undefined iterates nothing, like JS. After the own keys come each prototype's enumerable
    // string keys, skipping any key a nearer level has, even as a non-enumerable property.
    fn enumerable_keys(&self, value: &Value, node: Loc) -> JsResult<Vec<JsStr>> {
        match value {
            Value::Tool(t) => Ok(self
                .rt
                .tools
                .keys(t.path())?
                .into_iter()
                .map(JsStr::from)
                .collect()),
            Value::Undefined | Value::Null => Ok(Vec::new()),
            _ => {
                let source = crate::stdlib::object::enumerable_source(
                    &self.rt,
                    "for...in",
                    value,
                    Some(node),
                )?;
                let mut chain = vec![source.clone()];
                // A string's characters stand in an array, but its prototype is String.prototype.
                let mut proto = self
                    .rt
                    .builtins
                    .primitive_prototype(value)
                    .cloned()
                    .or_else(|| source.proto());
                while let Some(p) = proto {
                    proto = p.proto();
                    chain.push(p);
                }
                let mut out = Vec::new();
                for (depth, target) in chain.iter().enumerate() {
                    for key in object::keys(target) {
                        let prop = PropKey::Str(key.clone());
                        if !chain[..depth]
                            .iter()
                            .any(|level| object::has_own(level, &prop))
                        {
                            out.push(key);
                        }
                    }
                }
                Ok(out)
            }
        }
    }

    async fn for_in(
        &self,
        env: &Env,
        left: &ForHead,
        right: &Expr,
        body: &Stmt,
        _node: Loc,
        labels: Labels,
    ) -> JsResult<Completion> {
        let declared = self.loop_declaration(left, "for...in")?;
        let outer = if declared.map(|d| d.2).unwrap_or(false) {
            new_env(Some(env))
        } else {
            env.clone()
        };
        if let Some((pattern, mutable, true, loc)) = declared {
            self.predeclare_pattern(&outer, pattern, mutable, loc)?;
        }
        let right_value = self.eval(&outer, right).await?;
        let keys = self.enumerable_keys(&right_value, right.loc())?;
        let assignment = match left {
            ForHead::Pat(p) => {
                if matches!(p, Pat::Rest { .. } | Pat::Assign { .. }) {
                    return Err(type_error_at("Unsupported for...in binding.", p.loc()));
                }
                Some(p)
            }
            ForHead::Var(_) => None,
        };
        let left_loc = match left {
            ForHead::Var(d) => d.loc,
            ForHead::Pat(p) => p.loc(),
        };
        for key in keys {
            self.rt.interrupt.check()?;
            let value = Value::String(key);
            let body_env;
            if let Some((pattern, mutable, lexical, _)) = declared {
                if lexical {
                    body_env = new_env(Some(&outer));
                    self.predeclare_pattern(&body_env, pattern, mutable, left_loc)?;
                    self.declare_pattern(&body_env, pattern, value, mutable, left_loc, true)
                        .await?;
                } else {
                    body_env = outer.clone();
                    self.assign_pattern(&body_env, pattern, value, left_loc)
                        .await?;
                }
            } else {
                body_env = outer.clone();
                if let Some(p) = assignment {
                    self.assign_pattern(&body_env, p, value, left_loc).await?;
                }
            }
            let result = self.exec(&body_env, body).await?;
            if let Some(exit) = loop_exit(result, &labels) {
                return Ok(exit);
            }
        }
        Ok(Completion::Normal)
    }

    async fn try_stmt(
        &self,
        env: &Env,
        block: &Block,
        handler: &Option<CatchClause>,
        finalizer: &Option<Block>,
    ) -> JsResult<Completion> {
        let attempted = match self.block(env, block).await {
            Ok(c) => Ok(c),
            Err(e @ (Thrown::Interrupt | Thrown::GeneratorReturn(_))) => Err(e),
            Err(e) => match handler {
                None => Err(e),
                Some(h) => {
                    let caught = materialize_at(&self.rt, &e, self.error_stack_id.get());
                    let catch_env = new_env(Some(env));
                    let result: JsResult<Completion> = async {
                        if let Some(p) = &h.param {
                            self.declare_pattern(&catch_env, p, caught, true, h.loc, false)
                                .await?;
                        }
                        self.block(&catch_env, &h.body).await
                    }
                    .await;
                    result
                }
            },
        };
        let Some(f) = finalizer else { return attempted };
        let abrupt = |c: &Completion| !matches!(c, Completion::Normal);
        match attempted {
            Err(Thrown::Interrupt) => Err(Thrown::Interrupt),
            Err(e) => {
                let fin = self.block(env, f).await?;
                if abrupt(&fin) { Ok(fin) } else { Err(e) }
            }
            Ok(result) => {
                let fin = self.block(env, f).await?;
                if abrupt(&fin) { Ok(fin) } else { Ok(result) }
            }
        }
    }

    async fn var_decl(&self, env: &Env, node: &VarDecl) -> JsResult<()> {
        for decl in &node.declarations {
            let id = &decl.id;
            if node.kind == VarKind::Var {
                if let Some(init) = &decl.init {
                    let value = match id {
                        Pat::Ident(i) => self.eval_named(env, init, &i.name).await?,
                        _ => self.eval(env, init).await?,
                    };
                    self.assign_pattern(env, id, value, decl.loc).await?;
                }
                continue;
            }
            let value = match &decl.init {
                Some(init) => match id {
                    Pat::Ident(i) => self.eval_named(env, init, &i.name).await?,
                    _ => self.eval(env, init).await?,
                },
                None => Value::Undefined,
            };
            self.declare_pattern(env, id, value, node.kind != VarKind::Const, decl.loc, true)
                .await?;
        }
        Ok(())
    }
}

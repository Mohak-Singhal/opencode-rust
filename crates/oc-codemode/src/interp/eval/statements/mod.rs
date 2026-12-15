//! Statement execution: blocks, control flow, loops, `try`, and variable declarations.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::{Completion, Frame, has_label};
use crate::ast::{Block, Expr, Stmt, SwitchCase};
use crate::interp::errors::{
    JsResult, Thrown, locate, syntax_error, type_error_at, unsupported_syntax,
};
use crate::interp::{Env, new_env};
use crate::value::Value;

mod loops;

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
}

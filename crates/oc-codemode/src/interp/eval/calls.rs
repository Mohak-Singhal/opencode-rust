//! Call dispatch, argument evaluation, and function invocation.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::analysis::{pattern_names, uses_arguments};
use super::{Completion, Frame, callee_description, located, tool_call};
use crate::ast::{Expr, ExprOrSpread, Function, FunctionBody, FunctionKind, Loc, Pat};
use crate::interp::errors::{JsResult, Thrown, locate, range_error, type_error, type_error_at};
use crate::interp::function::Closure;
use crate::interp::limits::MAX_CALL_DEPTH;
use crate::interp::{Binding, Env, iteration, new_env};
use crate::object;
use crate::object::{HIDDEN, Obj, ObjKind, define};
use crate::value::Value;

impl Frame {
    /// The single dispatch for every invocation: call expressions and callbacks share it.
    pub fn call<'a>(
        &'a self,
        callable: Value,
        this: Value,
        args: Vec<Value>,
        node: Option<Loc>,
        callee: Option<&'a Expr>,
    ) -> LocalBoxFuture<'a, JsResult<Value>> {
        Box::pin(async move {
            match &callable {
                Value::Tool(t) => {
                    if t.path().is_empty() {
                        return Err(located(
                            type_error("tools is not a function."),
                            callee.map(|c| c.loc()).or(node),
                        ));
                    }
                    let promise = self.create_tool_call_promise(t.path().to_vec(), args, node)?;
                    return Ok(Value::Object(promise));
                }
                Value::Object(o) if o.is_callable() => {
                    if matches!(
                        object::get_str(o, "[[classConstructor]]"),
                        Ok(Value::Bool(true))
                    ) {
                        return Err(located(
                            type_error("Class constructor cannot be invoked without 'new'."),
                            node,
                        ));
                    }
                    if let Some(c) = o.closure() {
                        let c = c.clone();
                        return self.invoke_function(o.clone(), c, this, args, node).await;
                    }
                    if let Some(n) = o.native_fn() {
                        // A loop made only of built-in calls has no program call or loop back-edge to count.
                        self.rt.interrupt.check()?;
                        let n = n.clone();
                        let site = self.site(node);
                        let result = (n.call)(&self.rt, site, this, args).resolve().await;
                        return result.map_err(|e| locate(e, node));
                    }
                }
                _ => {}
            }
            let name = callee_description(callee).unwrap_or_else(|| "The called value".into());
            Err(located(
                type_error(format!("{name} is not a function.")),
                callee.map(|c| c.loc()).or(node),
            ))
        })
    }

    // The call returns its promise at once (2.3.1, tools are async host functions under a host namespace). The
    // arguments cross now, as host copies (`extensions::cross_arguments`): one that can't cross rejects the promise,
    // and promises in them are awaited first, after which the call is made again and the promise follows that call's.
    // The host call starts once they have crossed, and runs concurrently with the program.
    fn create_tool_call_promise(
        &self,
        path: Vec<Rc<str>>,
        args: Vec<Value>,
        node: Option<Loc>,
    ) -> JsResult<Obj> {
        tool_call(&self.rt, path, args, node)
    }

    pub(super) async fn call_arguments(
        &self,
        env: &Env,
        nodes: &[ExprOrSpread],
    ) -> JsResult<Vec<Value>> {
        let mut args = Vec::with_capacity(nodes.len());
        for n in nodes {
            match n {
                ExprOrSpread::Spread { argument, loc } => {
                    let spread = self.eval(env, argument).await?;
                    let cursor =
                        iteration::iterate(&self.rt, &spread, Some(*loc), self.site(Some(*loc)))
                            .await?;
                    let Some(cursor) = cursor else {
                        return Err(type_error_at(
                            "Spread arguments require a synchronous iterable.",
                            *loc,
                        ));
                    };
                    loop {
                        let step = cursor.next().await?;
                        if step.done {
                            break;
                        }
                        args.push(step.value);
                    }
                }
                ExprOrSpread::Expr(e) => args.push(self.eval(env, e).await?),
            }
        }
        Ok(args)
    }

    // A callback invoked by a built-in runs below the call that invoked the built-in, so the deeper counts.
    async fn invoke_function(
        &self,
        fn_obj: Obj,
        closure: Rc<Closure>,
        this: Value,
        args: Vec<Value>,
        node: Option<Loc>,
    ) -> JsResult<Value> {
        self.rt.interrupt.check()?;
        let depth = self.depth.get().max(self.ambient.depth) + 1;
        if depth > MAX_CALL_DEPTH {
            // Async functions included: since jobs run to completion (2.1), they no longer overflow the host stack
            // before reaching the limit.
            return Err(located(
                range_error("Maximum call stack size exceeded"),
                node,
            ));
        }
        let func = closure.func.clone();
        let class_constructor_body = matches!(
            object::get_str(&fn_obj, "[[classConstructorBody]]"),
            Ok(Value::Bool(true))
        );
        let captured = closure
            .env
            .borrow()
            .clone()
            .unwrap_or_else(|| new_env(None));
        let callsite = self.site(node);
        let function_name = object::get_str(&fn_obj, "name")
            .ok()
            .and_then(|value| match value {
                Value::String(name) => Some(name.to_rust()),
                _ => None,
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "<anonymous>".into());
        let stack_id = self
            .rt
            .push_error_frame(callsite.stack_id, function_name, callsite.node);
        let invocation = Rc::new(Frame::new(self.rt.clone(), depth, callsite));
        invocation.error_stack_id.set(stack_id);
        let param_env = new_env(Some(&captured));
        let arrow = func.kind == FunctionKind::Arrow;
        if !arrow {
            param_env.set_binding(
                Rc::from("this"),
                Binding {
                    mutable: false,
                    value: this,
                    initialized: true,
                },
            );
        }
        if !arrow && self.uses_arguments(&func) {
            let arguments = Obj::new(Some(self.rt.builtins.object.clone()), ObjKind::Arguments);
            for (i, a) in args.iter().enumerate() {
                define(&arguments, i.to_string().as_str(), a.clone(), object::DATA);
            }
            define(
                &arguments,
                "length",
                Value::Number(args.len() as f64),
                HIDDEN,
            );
            param_env.set_binding(
                Rc::from("arguments"),
                Binding {
                    mutable: true,
                    value: Value::Object(arguments),
                    initialized: true,
                },
            );
        }
        // Seed all parameters first so defaults cannot fall through to same-named outer bindings.
        for p in &func.params {
            for name in pattern_names(p) {
                param_env.set_binding(
                    name,
                    Binding {
                        mutable: true,
                        value: Value::Undefined,
                        initialized: false,
                    },
                );
            }
        }
        // Bind parameters (inside the promise for async functions, at the call otherwise).
        let bind = {
            let (invocation, param_env, func, rt) = (
                invocation.clone(),
                param_env.clone(),
                func.clone(),
                self.rt.clone(),
            );
            async move {
                let simple: Vec<Option<Rc<str>>> = func
                    .params
                    .iter()
                    .map(|p| {
                        if let Pat::Ident(i) = p {
                            Some(i.name.clone())
                        } else {
                            None
                        }
                    })
                    .collect();
                for (index, p) in func.params.iter().enumerate() {
                    if let Pat::Rest { argument, loc } = p {
                        let rest = Obj::array(
                            &rt.builtins.array,
                            args.get(index..).map(|s| s.to_vec()).unwrap_or_default(),
                        );
                        invocation
                            .declare_pattern(
                                &param_env,
                                argument,
                                Value::Object(rest),
                                true,
                                *loc,
                                true,
                            )
                            .await?;
                        break;
                    }
                    // A sloppy simple parameter list may repeat a name; the last occurrence wins, as in JS.
                    if let Pat::Ident(i) = p {
                        let last = simple
                            .iter()
                            .rposition(|n| n.as_ref().map(|n| n == &i.name).unwrap_or(false));
                        if last != Some(index) {
                            continue;
                        }
                    }
                    let value = args.get(index).cloned().unwrap_or(Value::Undefined);
                    invocation
                        .declare_pattern(&param_env, p, value, true, p.loc(), true)
                        .await?;
                }
                Ok::<(), Thrown>(())
            }
        };
        let body_frame = invocation.clone();
        let body_env = param_env.clone();
        let body_func = func.clone();
        let body = async move {
            match &body_func.body {
                FunctionBody::Block(b) => {
                    let var_env = new_env(Some(&body_env));
                    body_frame.hoist_vars(&var_env, &b.body, Some(&body_env));
                    match body_frame.block(&var_env, b).await? {
                        Completion::Return(v) => Ok(v),
                        _ => Ok(Value::Undefined),
                    }
                }
                FunctionBody::Expr(e) => body_frame.eval(&body_env, e).await,
            }
        };
        // Generators bind parameters at the call and defer only the body to the first `next()`.
        if func.is_generator {
            bind.await?;
            return Ok(self.create_generator(invocation, Box::pin(body), &fn_obj, func.is_async));
        }
        if !func.is_async {
            bind.await?;
            let result = body.await?;
            if class_constructor_body && !matches!(result, Value::Object(_)) {
                return Ok(param_env
                    .vars
                    .borrow()
                    .get("this")
                    .map(|binding| binding.value.clone())
                    .unwrap_or(Value::Undefined));
            }
            return Ok(result);
        }
        // The body runs now, nested in the caller's job, until it first suspends; its completion settles the promise.
        let made = super::super::promises::capability(&self.rt, None)?;
        let promise = made.promise.clone();
        let rt = self.rt.clone();
        let task = async move {
            let completion = async move {
                bind.await?;
                body.await
            }
            .await;
            made.settle_with(&rt, completion);
        };
        self.rt.runner.spawn_async(Box::pin(task), &promise);
        Ok(Value::Object(promise))
    }

    fn uses_arguments(&self, func: &Rc<Function>) -> bool {
        let key = Rc::as_ptr(func) as usize;
        if let Some(v) = self.rt.arguments_use.borrow().get(&key) {
            return *v;
        }
        let found = uses_arguments(func);
        self.rt.arguments_use.borrow_mut().insert(key, found);
        found
    }
}

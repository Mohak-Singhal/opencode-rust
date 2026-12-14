//! Generator creation, suspension, `yield`, and `yield*` delegation.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::Frame;
use crate::ast::{Expr, Loc};
use crate::interp::errors::{JsResult, Thrown, type_error, type_error_at};
use crate::interp::generators::{GeneratorHandle, ReqKind, suspend_body};
use crate::interp::iteration::builtin_cursor;
use crate::interp::{Env, iteration};
use crate::object;
use crate::object::{Obj, ObjKind};
use crate::value::{PropKey, Value};

impl Frame {
    pub(super) fn create_generator(
        &self,
        invocation: Rc<Frame>,
        run: LocalBoxFuture<'static, JsResult<Value>>,
        fn_obj: &Obj,
        asynchronous: bool,
    ) -> Value {
        // The body a generator object resumes: a `return()` request ends it with the returned value.
        let body: LocalBoxFuture<'static, JsResult<Value>> = Box::pin(async move {
            match run.await {
                Err(Thrown::GeneratorReturn(v)) => Ok(v),
                other => other,
            }
        });
        let handle = Rc::new(GeneratorHandle::new(asynchronous, body, invocation.clone()));
        *invocation.generator.borrow_mut() = Some(handle.clone());
        invocation.gen_async.set(asynchronous);
        let proto = match object::get(fn_obj, &PropKey::str("prototype")) {
            Ok(Value::Object(p)) => p,
            _ if asynchronous => self.rt.builtins.async_generator.clone(),
            _ => self.rt.builtins.generator.clone(),
        };
        Value::Object(Obj::new(Some(proto), ObjKind::Generator(handle)))
    }

    // Yield `value` and continue with the request that resumes the body: `next` supplies the value of the `yield`,
    // `throw` throws there, and `return` unwinds through `finally` blocks (an async generator awaits the value first).
    async fn suspend_generator(&self, value: Value) -> JsResult<Value> {
        let generator = self.generator.borrow().clone();
        let Some(generator) = generator else {
            return Err(type_error("yield is only valid inside a generator."));
        };
        let request = suspend_body(&self.rt, &generator, value).await;
        match request.kind {
            ReqKind::Next => Ok(request.value),
            ReqKind::Throw => Err(Thrown::Value(request.value)),
            ReqKind::Return => {
                if self.gen_async.get() {
                    Err(Thrown::GeneratorReturn(
                        self.await_value(request.value, None).await?,
                    ))
                } else {
                    Err(Thrown::GeneratorReturn(request.value))
                }
            }
        }
    }

    pub(super) async fn yield_expr(
        &self,
        env: &Env,
        argument: &Option<Box<Expr>>,
        delegate: bool,
        node: Loc,
    ) -> JsResult<Value> {
        if self.generator.borrow().is_none() {
            return Err(type_error_at(
                "yield is only valid inside a generator.",
                node,
            ));
        }
        let value = match argument {
            Some(a) => self.eval(env, a).await?,
            None => Value::Undefined,
        };
        if delegate {
            return self.delegate_yield(value, node).await;
        }
        let yielded = if self.gen_async.get() {
            self.await_value(value, Some(node)).await?
        } else {
            value
        };
        self.suspend_generator(yielded).await
    }

    async fn delegate_yield(&self, value: Value, node: Loc) -> JsResult<Value> {
        let asynchronous = self.gen_async.get();
        let builtin = builtin_cursor(&self.rt, &value);
        if let Some(cursor) = &builtin
            && !asynchronous
        {
            loop {
                let step = cursor.next().await?;
                if step.done {
                    return Ok(Value::Undefined);
                }
                match self.suspend_generator(step.value).await {
                    Ok(_) => continue,
                    Err(e @ Thrown::GeneratorReturn(_)) => {
                        cursor.close().await?;
                        return Err(e);
                    }
                    Err(Thrown::Value(_)) => {
                        cursor.close().await?;
                        return Err(type_error_at(
                            "The delegated iterator does not provide a throw() method.",
                            node,
                        ));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let site = self.site(Some(node));
        let custom = if builtin.is_none() {
            iteration::custom_iterator(&self.rt, &value, Some(node), asynchronous, site).await?
        } else {
            None
        };
        if builtin.is_none() && custom.is_none() {
            return Err(type_error_at(
                "yield* requires a compatible iterable value.",
                node,
            ));
        }
        // An async generator delegates to a synchronous iterator through CreateAsyncFromSyncIterator, as JS does.
        let iterator = if asynchronous && !custom.as_ref().is_some_and(|c| c.asynchronous) {
            iteration::async_from_sync(&self.rt, builtin, custom, Some(node))
        } else {
            custom.expect("the condition above means a custom iterator is present")
        };
        let mut kind = ReqKind::Next;
        let mut input = Value::Undefined;
        loop {
            let method = match kind {
                ReqKind::Next => iterator.next.clone(),
                ReqKind::Return => object::get(&iterator.iterator, &PropKey::str("return"))?,
                ReqKind::Throw => object::get(&iterator.iterator, &PropKey::str("throw"))?,
            };
            if method.is_nullish() {
                if kind == ReqKind::Return {
                    let input = if asynchronous {
                        self.await_value(input, Some(node)).await?
                    } else {
                        input
                    };
                    return Err(Thrown::GeneratorReturn(input));
                }
                iteration::close_iterator(&self.rt, &iterator, Some(node), site).await?;
                return Err(type_error_at(
                    "The delegated iterator does not provide a throw() method.",
                    node,
                ));
            }
            let label = match kind {
                ReqKind::Next => "next",
                ReqKind::Return => "return",
                ReqKind::Throw => "throw",
            };
            let method = iteration::require_iterator_method(
                method,
                &format!("Iterator {label}"),
                Some(node),
            )?;
            let called = self
                .call(
                    method,
                    Value::Object(iterator.iterator.clone()),
                    vec![input.clone()],
                    Some(node),
                    None,
                )
                .await?;
            let called = if iterator.asynchronous {
                self.await_value(called, Some(node)).await?
            } else {
                called
            };
            let result = iteration::require_iterator_object(
                called,
                &format!("Iterator {label}() result"),
                Some(node),
            )?;
            let done = object::get(&result, &PropKey::str("done"))?.truthy();
            let result_value = object::get(&result, &PropKey::str("value"))?;
            if done {
                if kind == ReqKind::Return {
                    return Err(Thrown::GeneratorReturn(result_value));
                }
                return Ok(result_value);
            }
            // Delegated values are yielded as they are; an async generator's inner promise already settled them.
            match self.suspend_generator(result_value).await {
                Ok(v) => {
                    kind = ReqKind::Next;
                    input = v;
                }
                Err(Thrown::GeneratorReturn(v)) => {
                    kind = ReqKind::Return;
                    input = v;
                }
                Err(Thrown::Value(v)) => {
                    kind = ReqKind::Throw;
                    input = v;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

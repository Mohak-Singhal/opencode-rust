//! Host-function globals and value conversion across the extension boundary. Port of
//! `interpreter/extensions.ts`.

use std::rc::Rc;
use std::sync::Arc;

use futures::future::BoxFuture;

use super::errors::{ErrorType, JsResult, Thrown, range_error, type_error};
use super::function::{NResult, NativeFn, native};
use super::globals::{create_error_value, error_to_string};
use super::limits::{MAX_ARRAY_LENGTH, MAX_VALUE_DEPTH};
use super::{Rt, Site};
use crate::host::{
    CallResult, ExtensionInvocation, HostCall, HostFunction, HostKey, HostProperty, HostValue,
};
use crate::object::{
    BytesData, Getter, HIDDEN, MapData, Obj, ObjKind, define, define_accessor, define_data,
};
use crate::value::{PropKey, Sym, Value};

const UNCROSSED: [&str; 4] = ["stack", "constructor", "toString", "__proto__"];

mod to_host;

pub use to_host::{Crossed, cross_arguments, to_host};
/// A host value as program values.
pub fn from_host(rt: &Rt, value: &HostValue, label: &str, depth: usize) -> JsResult<Value> {
    from_host_with(rt, value, label, depth, false)
}

// As `from_host`; `installed` for a value among the globals, whose functions never cross back.
fn from_host_with(
    rt: &Rt,
    value: &HostValue,
    label: &str,
    depth: usize,
    installed: bool,
) -> JsResult<Value> {
    if depth > MAX_VALUE_DEPTH {
        return Err(type_error(format!(
            "{label} exceeds the maximum value depth of {MAX_VALUE_DEPTH}."
        )));
    }
    let b = &rt.builtins;
    let next = |item: &HostValue, path: &str| from_host_with(rt, item, path, depth + 1, installed);
    Ok(match value {
        HostValue::Undefined => Value::Undefined,
        HostValue::Null => Value::Null,
        HostValue::Bool(v) => Value::Bool(*v),
        HostValue::Number(n) => Value::Number(*n),
        HostValue::String(s) => Value::str(s),
        HostValue::Function(f) => {
            let made = wrap(rt, f.clone(), label, None);
            if !installed && let Value::Object(o) = &made {
                rt.hosted
                    .borrow_mut()
                    .insert(o.addr(), (o.clone(), f.clone()));
            }
            made
        }
        HostValue::Unrepresentable(description) => {
            return Err(type_error(format!(
                "{label} produced {description}, which the program cannot hold."
            )));
        }
        HostValue::Date(t) => Value::Object(Obj::new(
            Some(b.date.clone()),
            ObjKind::Date(std::cell::Cell::new(*t)),
        )),
        HostValue::RegExp { source, flags } => Value::Object(
            crate::stdlib::regexp::construct_regexp_literal(rt, source, flags)?,
        ),
        HostValue::Bytes(bytes) => Value::Object(Obj::new(
            Some(b.uint8_array.clone()),
            ObjKind::Bytes(BytesData::new(bytes.clone())),
        )),
        HostValue::Buffer(bytes) => Value::Object(Obj::new(
            Some(b.buffer.clone()),
            ObjKind::Bytes(BytesData::node(bytes.clone())),
        )),
        HostValue::Error {
            name,
            message,
            cause,
            fields,
        } => error_from_host(rt, label, name, message, cause, fields, &next)?,
        HostValue::Url(href) => crate::stdlib::url::url_value(rt, href)?,
        HostValue::SearchParams(pairs) => {
            crate::stdlib::url::search_params_value(rt, pairs.clone())
        }
        HostValue::Headers(list) => crate::stdlib::headers::headers_value(rt, list.clone()),
        HostValue::Map(entries) => {
            let mut data = MapData::default();
            for (k, v) in entries {
                data.set(next(k, label)?, next(v, label)?);
            }
            Value::Object(Obj::new(
                Some(b.map.clone()),
                ObjKind::Map(std::cell::RefCell::new(data)),
            ))
        }
        HostValue::Set(items) => {
            let mut data = MapData::default();
            for v in items {
                let v = next(v, label)?;
                data.set(v.clone(), v);
            }
            Value::Object(Obj::new(
                Some(b.set.clone()),
                ObjKind::Set(std::cell::RefCell::new(data)),
            ))
        }
        HostValue::Array(items) => array_from_host(rt, label, items, &next)?,
        HostValue::SparseArray { length, entries } => {
            sparse_array_from_host(rt, label, *length, entries, &next)?
        }
        HostValue::GetterThrows(thrown) => {
            // Copying an object field invokes the host getter. Preserve the
            // actual thrown value, without pretending the host call rejected.
            return Err(Thrown::Value(next(thrown, label)?));
        }
        HostValue::Object(fields) => {
            let copied = Obj::ordinary(&b.object);
            for (k, v) in fields {
                if k == "__proto__" {
                    continue;
                }
                define_data(&copied, k.as_str(), next(v, &format!("{label}.{k}"))?);
            }
            Value::Object(copied)
        }
        HostValue::Live(props) => live_from_host(rt, label, props, &next)?,
    })
}

fn error_from_host(
    rt: &Rt,
    label: &str,
    name: &str,
    message: &str,
    cause: &Option<Box<HostValue>>,
    fields: &[(String, HostValue)],
    next: &dyn Fn(&HostValue, &str) -> JsResult<Value>,
) -> JsResult<Value> {
    let b = &rt.builtins;
    Ok({
        let t = ErrorType::from_name(name).unwrap_or(ErrorType::Error);
        let copied = create_error_value(b.error(t), Some(message));
        if let Some(c) = cause
            && let Ok(v) = next(c, &format!("{label}.cause"))
        {
            define(&copied, "cause", v, HIDDEN);
        }
        for (k, v) in fields {
            if UNCROSSED.contains(&k.as_str()) || matches!(v, HostValue::Function(_)) {
                continue;
            }
            match next(v, &format!("{label}.{k}")) {
                Ok(v) => define_data(&copied, k.as_str(), v),
                Err(Thrown::Pending(_)) => continue,
                Err(e) => return Err(e),
            }
        }
        // v2.4.2 host Error copies expose plain Error: message stack text, including
        // the nested cause. This is non-enumerable, as the original host stack is.
        if rt.compatibility == crate::codemode::CompatibilityProfile::OpenCodeV242 {
            let stack = error_to_string(&copied);
            define(&copied, "stack", Value::str(&stack), HIDDEN);
        }
        Value::Object(copied)
    })
}

fn array_from_host(
    rt: &Rt,
    label: &str,
    items: &[HostValue],
    next: &dyn Fn(&HostValue, &str) -> JsResult<Value>,
) -> JsResult<Value> {
    let b = &rt.builtins;
    Ok({
        if items.len() > MAX_ARRAY_LENGTH {
            return Err(range_error(format!(
                "{label} produced an array of {} items; at most {MAX_ARRAY_LENGTH} can cross.",
                items.len()
            )));
        }
        let mut out = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            out.push(next(item, &format!("{label}[{i}]"))?);
        }
        Value::Object(Obj::array(&b.array, out))
    })
}

fn sparse_array_from_host(
    rt: &Rt,
    label: &str,
    length: usize,
    entries: &[(usize, HostValue)],
    next: &dyn Fn(&HostValue, &str) -> JsResult<Value>,
) -> JsResult<Value> {
    let b = &rt.builtins;
    Ok({
        if length > MAX_ARRAY_LENGTH {
            return Err(range_error(format!(
                "{label} produced an array of {length} items; at most {MAX_ARRAY_LENGTH} can cross."
            )));
        }
        let mut out = vec![None; length];
        for (i, item) in entries {
            if *i >= length {
                return Err(type_error(format!(
                    "{label} produced an invalid sparse array index {i}."
                )));
            }
            out[*i] = Some(next(item, &format!("{label}[{i}]"))?);
        }
        Value::Object(Obj::array_holes(&b.array, out))
    })
}

fn live_from_host(
    rt: &Rt,
    label: &str,
    props: &[(HostKey, HostProperty)],
    next: &dyn Fn(&HostValue, &str) -> JsResult<Value>,
) -> JsResult<Value> {
    let b = &rt.builtins;
    Ok({
        let copied = Obj::ordinary(&b.object);
        for (key, property) in props {
            let (key, path): (PropKey, String) = match key {
                HostKey::String(k) => (PropKey::str(k), format!("{label}.{k}")),
                HostKey::AsyncIterator => (
                    PropKey::Sym(Sym::AsyncIterator),
                    format!("{label}[Symbol.asyncIterator]"),
                ),
            };
            match property {
                HostProperty::Value(v) => define_data(&copied, key, next(v, &path)?),
                HostProperty::Getter(read) => {
                    let read = read.clone();
                    let getter: Getter =
                        std::rc::Rc::new(move |_| from_host(&super::rt(), &read(), &path, 0));
                    define_accessor(&copied, key, Some(getter), None);
                }
            }
        }
        Value::Object(copied)
    })
}

struct ExtensionGuard {
    host: Arc<dyn crate::host::Host>,
    call: Option<ExtensionInvocation>,
}

impl Drop for ExtensionGuard {
    fn drop(&mut self) {
        if let Some(call) = self.call.take() {
            self.host.extension_after(&call, &CallResult::Interrupted);
        }
    }
}

/// A host function as a program function. Arguments cross in (see [`cross_arguments`]); for a global, the
/// `extension.before` hook runs before the host function is called, so a call it denies never reaches the host. The
/// host's result, or what it threw, crosses out so the program catches a copy, and `extension.after` sees how the call
/// ended. Functions inside results are part of a value's API and skip the hooks. A denied call fails the way the global
/// would: an async global rejects its promise, a sync one throws. An argument that can't cross rejects an async call's
/// promise and throws from a sync call; promises in the arguments are awaited first, and the call is then made again
/// (an async call's promise follows the one that call returns; a sync call waits where it is, as `await` would).
pub fn wrap(rt: &Rt, f: Arc<dyn HostFunction>, label: &str, extension: Option<String>) -> Value {
    let label: Rc<str> = Rc::from(label);
    let extension: Option<Rc<str>> = extension.map(|e| Rc::from(e.as_str()));
    let name = f.name().to_string();
    let length = f.length();
    // A constructible host function: `new` calls it as a plain call does (#64472).
    let construct: Option<super::function::NativeConstruct> = if f.constructible() {
        let (f, label, extension) = (f.clone(), label.clone(), extension.clone());
        Some(Rc::new(move |rt, site, values, _| {
            call_host(
                rt,
                site,
                f.clone(),
                label.clone(),
                extension.clone(),
                values,
            )
        }))
    } else {
        None
    };
    Value::Object(native(
        &rt.builtins.function,
        &name,
        length,
        NativeFn {
            call: Rc::new(move |rt, site, _, values| {
                call_host(
                    rt,
                    site,
                    f.clone(),
                    label.clone(),
                    extension.clone(),
                    values,
                )
            }),
            construct,
            callback: true,
        },
    ))
}

fn call_host(
    rt: &Rt,
    site: Site,
    f: Arc<dyn HostFunction>,
    label: Rc<str>,
    extension: Option<Rc<str>>,
    values: Vec<Value>,
) -> NResult {
    let crossed = cross_arguments(&values, &label, true);
    if f.asynchronous() {
        let promise = match rt.runner.new_promise(rt) {
            Ok(p) => p,
            Err(e) => return NResult::err(e),
        };
        let resolving = rt.runner.resolving(&promise, site.node);
        match crossed {
            Err(e) => resolving.reject(rt, e),
            Ok(Crossed::Waiting(waiting)) => {
                let task_rt = rt.clone();
                let task = async move {
                    let rt = task_rt;
                    for p in waiting {
                        if let Err(e) =
                            super::runner::await_value(&rt, Value::Object(p), None).await
                        {
                            return resolving.reject(&rt, e);
                        }
                    }
                    match call_host(&rt, site, f, label, extension, values)
                        .resolve()
                        .await
                    {
                        Ok(v) => resolving.resolve(&rt, v),
                        Err(e) => resolving.reject(&rt, e),
                    }
                };
                rt.runner.spawn_async(Box::pin(task), &promise);
            }
            Ok(Crossed::Ready(args)) => {
                let hooked = hooks(rt, &label, &extension, &args);
                let work: BoxFuture<'static, Result<HostValue, HostValue>> = Box::pin(async move {
                    hooked.before().await?;
                    let called = f.call(args);
                    hooked.settle(called).await
                });
                settle_later(rt, work, label.to_string(), resolving);
            }
        }
        return NResult::ok(Value::Object(promise));
    }
    let args = match crossed {
        Err(e) => return NResult::err(e),
        Ok(Crossed::Waiting(waiting)) => {
            let rt = rt.clone();
            return NResult::future(async move {
                for p in waiting {
                    super::runner::await_value(&rt, Value::Object(p), None).await?;
                }
                call_host(&rt, site, f, label, extension, values)
                    .resolve()
                    .await
            });
        }
        Ok(Crossed::Ready(args)) => args,
    };
    let hooked = hooks(rt, &label, &extension, &args);
    if let Err(reason) = hooked.blocking_before(rt) {
        return NResult::err(reason);
    }
    match f.call(args) {
        HostCall::Pending(work) => {
            let work: BoxFuture<'static, Result<HostValue, HostValue>> =
                Box::pin(async move { hooked.settle(HostCall::Pending(work)).await });
            NResult::Ready(pending(rt, work, label.to_string(), site.node))
        }
        // A value now, or host work the job waits for (#64363).
        ready => {
            let settled = rt.runner.block_on(rt, hooked.settle(ready));
            NResult::Ready(match settled {
                Err(e) => Err(e),
                Ok(Ok(v)) => from_host(rt, &v, &label, 0),
                Ok(Err(reason)) => Err(cross(rt, &reason, &label)),
            })
        }
    }
}

fn hooks(rt: &Rt, label: &str, extension: &Option<Rc<str>>, args: &[HostValue]) -> Hooked {
    let invocation = extension.as_ref().map(|extension| ExtensionInvocation {
        id: rt.tools.next_call_id(),
        extension: extension.to_string(),
        name: label.to_string(),
        args: args.to_vec(),
    });
    Hooked {
        host: rt.tools.host.clone(),
        invocation,
        label: label.to_string(),
    }
}

/// What the host threw, as the program catches it.
fn cross(rt: &Rt, reason: &HostValue, label: &str) -> Thrown {
    match from_host(rt, reason, label, 0) {
        Ok(v) => Thrown::Value(v),
        Err(e) => e,
    }
}

/// The hooks around one call (none for functions inside results).
struct Hooked {
    host: Arc<dyn crate::host::Host>,
    invocation: Option<ExtensionInvocation>,
    label: String,
}

impl Hooked {
    async fn before(&self) -> Result<(), HostValue> {
        match &self.invocation {
            Some(call) => self.host.extension_before(call).await,
            None => Ok(()),
        }
    }

    // The `before` hook of a synchronous global holds the current job.
    fn blocking_before(&self, rt: &Rt) -> JsResult<()> {
        if self.invocation.is_none() {
            return Ok(());
        }
        match rt.runner.block_on(rt, self.before())? {
            Ok(()) => Ok(()),
            Err(reason) => Err(cross(rt, &reason, &self.label)),
        }
    }

    // The host's outcome, with `extension.after` observing how the call ended.
    async fn settle(self, called: HostCall) -> Result<HostValue, HostValue> {
        let mut guard = ExtensionGuard {
            host: self.host.clone(),
            call: self.invocation,
        };
        let result = match called {
            HostCall::Ready(r) => r,
            HostCall::Pending(work) | HostCall::Block(work) => work.await,
        };
        if let Some(call) = guard.call.take() {
            let observed = match &result {
                Ok(_) => CallResult::Success(None),
                Err(e) => CallResult::Failure(format!("{e:?}")),
            };
            self.host.extension_after(&call, &observed);
        }
        result
    }
}

// An asynchronous host call: the program holds a promise that settles when the host's work does.
fn pending(
    rt: &Rt,
    work: BoxFuture<'static, Result<HostValue, HostValue>>,
    label: String,
    site: Option<crate::ast::Loc>,
) -> JsResult<Value> {
    let promise = rt.runner.new_promise(rt)?;
    let resolving = rt.runner.resolving(&promise, site);
    settle_later(rt, work, label, resolving);
    Ok(Value::Object(promise))
}

// Settles `resolving` with the host's work, in a later job, like I/O.
fn settle_later(
    rt: &Rt,
    work: BoxFuture<'static, Result<HostValue, HostValue>>,
    label: String,
    resolving: super::runner::Resolving,
) {
    rt.runner.host(Box::pin(async move {
        let outcome = work.await;
        Box::new(move || {
            let rt = super::rt();
            match outcome {
                Ok(v) => match from_host(&rt, &v, &label, 0) {
                    Ok(value) => resolving.resolve(&rt, value),
                    Err(e) => resolving.reject(&rt, e),
                },
                Err(reason) => resolving.reject(&rt, cross(&rt, &reason, &label)),
            }
        }) as Box<dyn FnOnce()>
    }));
}

/// The global bindings of one run's extensions.
pub fn extension_globals(rt: &Rt) -> JsResult<Vec<(String, Value)>> {
    let mut out = Vec::new();
    for extension in &rt.extensions {
        for (name, value) in extension.values() {
            let value = extension_value(rt, extension.name(), &name, &value)?;
            out.push((name, value));
        }
    }
    Ok(out)
}

/// One extension global as a program value (upstream `extensionValue`): a function fires the extension hooks around
/// its calls, at any depth of the global's plain objects, named by its path (`fs.readFile`); anything else is copied
/// in. Nothing in a global crosses back to the host as itself.
fn extension_value(rt: &Rt, extension: &str, label: &str, value: &HostValue) -> JsResult<Value> {
    match value {
        HostValue::Function(f) => {
            let value = wrap(rt, f.clone(), label, Some(extension.to_string()));
            if let Value::Object(object) = &value {
                for (key, item) in f.properties() {
                    let property =
                        extension_value(rt, extension, &format!("{label}.{key}"), &item)?;
                    define_data(object, key.as_str(), property);
                }
            }
            Ok(value)
        }
        HostValue::Object(fields) => {
            let copied = Obj::ordinary(&rt.builtins.object);
            for (key, item) in fields {
                if key == "__proto__" {
                    continue;
                }
                define_data(
                    &copied,
                    key.as_str(),
                    extension_value(rt, extension, &format!("{label}.{key}"), item)?,
                );
            }
            Ok(Value::Object(copied))
        }
        other => from_host_with(rt, other, label, 0, true),
    }
}

/// Whether a host value can be an extension global: a function or an object.
pub fn is_global_value(value: &HostValue) -> bool {
    match value {
        HostValue::Undefined
        | HostValue::Null
        | HostValue::Bool(_)
        | HostValue::Number(_)
        | HostValue::String(_) => false,
        HostValue::Unrepresentable(what) => what != "a symbol" && what != "a bigint",
        _ => true,
    }
}

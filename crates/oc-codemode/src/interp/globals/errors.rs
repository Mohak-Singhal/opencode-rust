//! Error/`Function`/`Symbol` global constructors (extracted from
//! `interp/globals.rs`; used by the global table there).

use std::rc::Rc;

use super::super::Rt;
use super::super::coerce::{coerce_to_integer, coerce_to_string};
use super::super::errors::*;
use super::super::eval::call_value;
use super::super::function::{
    NResult, NativeFn, arg, constants, constructor, method, methods, native, prototype_from,
    receiver,
};
use super::super::limits::check_array_length;
use super::{construct_error, error_to_string};
use crate::object::{FROZEN, Getter, HIDDEN, define, define_accessor, get, get_str};
use crate::value::{PropKey, Sym, Value};

/// An error constructor such as `Error` or `TypeError`; callable with or without `new`, like JS.
pub(super) fn error_global(rt: &Rt, error_type: ErrorType) -> Value {
    let b = &rt.builtins;
    let prototype = b.error(error_type).clone();
    let p2 = prototype.clone();
    let ctor = constructor(
        &b.function,
        &prototype,
        error_type.name(),
        if error_type == ErrorType::AggregateError {
            2
        } else {
            1
        },
        NativeFn {
            call: Rc::new(move |rt, site, _, args| {
                construct_error(rt, site, error_type, args, p2.clone())
            }),
            construct: Some(Rc::new(move |rt, site, args, new_target| {
                let proto = prototype_from(&new_target, rt.builtins.error(error_type));
                construct_error(rt, site, error_type, args, proto)
            })),
            callback: true,
        },
    );
    if error_type == ErrorType::Error {
        methods(
            &b.function,
            &prototype,
            vec![method("toString", 0, |_, _, this, _| {
                NResult::Ready(
                    receiver(&this, "Error.prototype.toString", |_| true)
                        .map(|o| Value::str(&error_to_string(&o))),
                )
            })],
        );
        methods(
            &b.function,
            &ctor,
            vec![method("isError", 1, |_, _, _, args| {
                NResult::ok(matches!(arg(&args, 0), Value::Object(o) if o.is_error()))
            })],
        );
        return Value::Object(ctor);
    }
    // Derived constructors extend Error itself, so its statics are inherited.
    if let Ok(Value::Object(error_ctor)) =
        get(b.error(ErrorType::Error), &PropKey::str("constructor"))
    {
        ctor.set_proto(Some(error_ctor));
    }
    Value::Object(ctor)
}

// CreateListFromArrayLike: `apply` reads `length` and the indexed properties of any object.
fn list_from_array_like(value: &Value) -> JsResult<Vec<Value>> {
    match value {
        Value::Undefined | Value::Null => Ok(Vec::new()),
        Value::Object(o) if o.is_array() => Ok(o.array_values()),
        Value::Object(o) => {
            let raw_length = get_str(o, "length")?;
            if matches!(raw_length, Value::BigInt(_)) {
                return Err(type_error("Cannot convert a BigInt value to a number."));
            }
            let length = coerce_to_integer(&raw_length).max(0.0);
            check_array_length(length)?;
            let mut out = Vec::new();
            for i in 0..length as usize {
                out.push(get(o, &PropKey::str(&i.to_string()))?);
            }
            Ok(out)
        }
        _ => Err(type_error(
            "Function.prototype.apply expects an array-like argument list.",
        )),
    }
}

// Function.prototype.constructor exists so `fn.constructor === Function` holds; dynamic code is unsupported.
pub(super) fn function_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let target = |this: &Value, m: &str| {
        receiver(this, &format!("Function.prototype.{m}"), |o| {
            o.is_callable()
        })
    };
    methods(
        &b.function,
        &b.function,
        vec![
            method("call", 1, move |rt, site, this, args| {
                let f = match target(&this, "call") {
                    Ok(f) => f,
                    Err(e) => return NResult::err(e),
                };
                let rt = rt.clone();
                NResult::future(async move {
                    call_value(
                        &rt,
                        &Value::Object(f),
                        arg(&args, 0),
                        args.get(1..).map(|s| s.to_vec()).unwrap_or_default(),
                        site,
                    )
                    .await
                })
            }),
            method("apply", 2, move |rt, site, this, args| {
                let f = match target(&this, "apply") {
                    Ok(f) => f,
                    Err(e) => return NResult::err(e),
                };
                let list = match list_from_array_like(&arg(&args, 1)) {
                    Ok(l) => l,
                    Err(e) => return NResult::err(e),
                };
                let rt = rt.clone();
                NResult::future(async move {
                    call_value(&rt, &Value::Object(f), arg(&args, 0), list, site).await
                })
            }),
            method("bind", 1, move |rt, _, this, args| {
                let f = match target(&this, "bind") {
                    Ok(f) => f,
                    Err(e) => return NResult::err(e),
                };
                let bound: Vec<Value> = args.get(1..).map(|s| s.to_vec()).unwrap_or_default();
                let name = format!(
                    "bound {}",
                    coerce_to_string(&get_str(&f, "name").unwrap_or_default())
                );
                let length = f
                    .func()
                    .map(|k| k.length)
                    .unwrap_or(0)
                    .saturating_sub(bound.len());
                let this_arg = arg(&args, 0);
                let fv = Value::Object(f);
                let bound_fn = native(
                    &rt.builtins.function,
                    &name,
                    length,
                    NativeFn {
                        call: Rc::new(move |rt, site, _, rest| {
                            let (rt, fv, this_arg) = (rt.clone(), fv.clone(), this_arg.clone());
                            let mut all = bound.clone();
                            all.extend(rest);
                            NResult::future(async move {
                                call_value(&rt, &fv, this_arg, all, site).await
                            })
                        }),
                        construct: None,
                        callback: true,
                    },
                );
                NResult::ok(Value::Object(bound_fn))
            }),
        ],
    );
    let reject: super::super::function::NativeCall = Rc::new(|_, _, _, _| {
        NResult::err(type_error(
            "The Function constructor is not supported; write the function inline.",
        ))
    });
    Value::Object(constructor(
        &b.function,
        &b.function,
        "Function",
        1,
        NativeFn {
            call: reject.clone(),
            construct: Some(Rc::new(move |rt, site, args, _| {
                reject(rt, site, Value::Undefined, args)
            })),
            callback: true,
        },
    ))
}

pub(super) fn symbol_global(rt: &Rt) -> Value {
    let symbol = native(
        &rt.builtins.function,
        "Symbol",
        0,
        NativeFn {
            call: Rc::new(|_, _, _, _| {
                NResult::err(type_error(
                    "Symbol is not callable; only Symbol.asyncIterator, Symbol.iterator, Symbol.toPrimitive and Symbol.toStringTag are available.",
                ))
            }),
            construct: None,
            callback: false,
        },
    );
    // Symbol primitives resolve properties through the same prototype object.
    // The pinned Bun runtime exposes Symbol.prototype and its descriptor.
    let proto = rt.builtins.symbol.clone();
    methods(
        &rt.builtins.function,
        &proto,
        vec![
            method("toString", 0, |_, _, this, _| match this {
                Value::Symbol(symbol) => NResult::ok(Value::str(symbol.description())),
                _ => NResult::err(type_error(
                    "Symbol.prototype.toString called on incompatible receiver.",
                )),
            }),
            method("valueOf", 0, |_, _, this, _| match this {
                Value::Symbol(symbol) => NResult::ok(Value::Symbol(symbol)),
                _ => NResult::err(type_error(
                    "Symbol.prototype.valueOf called on incompatible receiver.",
                )),
            }),
        ],
    );
    let description: Getter = Rc::new(|this| match this {
        Value::Symbol(symbol) => Ok(Value::str(match symbol {
            Sym::Iterator => "Symbol.iterator",
            Sym::AsyncIterator => "Symbol.asyncIterator",
            Sym::ToPrimitive => "Symbol.toPrimitive",
            Sym::ToStringTag => "Symbol.toStringTag",
        })),
        _ => Err(type_error(
            "Symbol.prototype.description called on incompatible receiver.",
        )),
    });
    define_accessor(&proto, "description", Some(description), None);
    define(&proto, "constructor", Value::Object(symbol.clone()), HIDDEN);
    define(&symbol, "prototype", Value::Object(proto), FROZEN);
    constants(
        &symbol,
        vec![
            ("asyncIterator", Value::Symbol(Sym::AsyncIterator)),
            ("iterator", Value::Symbol(Sym::Iterator)),
            ("toPrimitive", Value::Symbol(Sym::ToPrimitive)),
            ("toStringTag", Value::Symbol(Sym::ToStringTag)),
        ],
    );
    Value::Object(symbol)
}

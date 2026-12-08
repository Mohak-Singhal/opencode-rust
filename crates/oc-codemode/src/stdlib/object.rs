//! `Object` statics and `Object.prototype`. Port of `stdlib/object.ts`.

use std::collections::HashSet;
use std::rc::Rc;

use crate::ast::Loc;
use crate::interp::callback::invoke;
use crate::interp::coerce::{Hint, coerce_to_string, to_primitive};
use crate::interp::errors::{JsResult, Thrown, invalid_data, locate, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, fn_, method, methods, receiver,
};
use crate::interp::iteration::{self, preserve_consumer_error};
use crate::interp::references::reject_circular_insertion_seen;
use crate::interp::{Rt, describe_value};
use crate::object::{
    HIDDEN, Obj, ObjKind, Slot, define, define_data, entries, enumerable_keys, get, get_own,
    has_own, has_prototype, keys, own, own_keys, set,
};
use crate::value::{JsStr, PropKey, Sym, Value};

// ToObject for enumeration.
pub fn enumerable_source(rt: &Rt, label: &str, value: &Value, node: Option<Loc>) -> JsResult<Obj> {
    let at = |e: Thrown| locate(e, node);
    match value {
        Value::Undefined | Value::Null => Err(at(type_error(format!(
            "{label} cannot convert {} to an object.",
            describe_value(value)
        )))),
        Value::Object(o) if o.is_promise() => Err(at(invalid_data(format!(
            "{label} received an un-awaited Promise; await it before inspecting the result."
        )))),
        Value::Tool(_) => Err(at(invalid_data(format!(
            "{label} cannot read tools: it is a namespace of host functions, not plain data. Use Object.keys(tools) for its names."
        )))),
        Value::String(s) => Ok(Obj::array(
            &rt.builtins.array,
            iteration::string_code_points(s),
        )),
        Value::Object(o) => Ok(o.clone()),
        _ => Ok(Obj::ordinary(&rt.builtins.object)),
    }
}

pub fn object_assign(rt: &Rt, args: &[Value]) -> JsResult<Value> {
    let target = arg(args, 0);
    let Value::Object(t) = &target else {
        return Err(type_error(format!(
            "Object.assign expects a data object or array target, received {}.",
            describe_value(&target)
        )));
    };
    let mut seen = HashSet::new();
    for source in args.iter().skip(1) {
        if source.is_nullish() {
            continue;
        }
        let from = enumerable_source(rt, "Object.assign(...)", source, None)?;
        for key in enumerable_keys(&from) {
            let value = get_own(&from, &key)?;
            reject_circular_insertion_seen(t, &value, "Object.assign result", &mut seen)?;
            if !set(t, &key, value)? {
                return Err(type_error(format!(
                    "Cannot assign to read only property '{}'.",
                    key.display()
                )));
            }
        }
    }
    Ok(target)
}

fn class_tag(value: &Value) -> &'static str {
    match value {
        Value::Null => "Null",
        Value::Undefined => "Undefined",
        Value::Object(o) => o.tag(),
        Value::String(_) => "String",
        Value::Number(_) => "Number",
        Value::Bool(_) => "Boolean",
        Value::Symbol(_) => "Symbol",
        _ => "Object",
    }
}

fn property_key(value: &Value) -> PropKey {
    match value {
        Value::Symbol(s) => PropKey::Sym(*s),
        other => PropKey::Str(coerce_to_string(other)),
    }
}

// SetIntegrityLevel: primitives pass through.
fn restrict(level: &str, value: Value) -> JsResult<Value> {
    let Value::Object(o) = &value else {
        return Ok(value);
    };
    o.0.extensible.set(false);
    if level == "preventExtensions" {
        return Ok(value);
    }
    if let Some(b) = o.bytes()
        && b.length > 0
    {
        return Err(type_error(format!(
            "Cannot {level} array buffer views with elements."
        )));
    }
    for slot in o.0.props.borrow_mut().values_mut() {
        match slot {
            Slot::Data { attrs, .. } => {
                attrs.configurable = false;
                if level == "freeze" {
                    attrs.writable = false;
                }
            }
            Slot::LazyData { attrs, .. } => {
                attrs.configurable = false;
                if level == "freeze" {
                    attrs.writable = false;
                }
            }
            Slot::Accessor { configurable, .. } => *configurable = false,
            Slot::JsAccessor { configurable, .. } => *configurable = false,
        }
    }
    if let Some(a) = o.array_data() {
        a.borrow_mut().elements = crate::object::Attributes {
            writable: level == "seal",
            enumerable: true,
            configurable: false,
        };
    }
    Ok(value)
}

// TestIntegrityLevel.
fn integrity(value: &Value, frozen: bool) -> bool {
    let Value::Object(o) = value else { return true };
    if o.extensible() {
        return false;
    }
    own_keys(o).iter().all(|k| match own(o, k) {
        Some(slot) => !slot.configurable() && !(frozen && slot.writable_data() == Some(true)),
        None => false,
    })
}

async fn object_from_entries(rt: Rt, source: Value, site: crate::interp::Site) -> JsResult<Value> {
    let out = Obj::ordinary(&rt.builtins.object);
    let cursor = iteration::iterate(&rt, &source, None, site).await?;
    let Some(cursor) = cursor else {
        return Err(iteration::not_iterable(&source));
    };
    loop {
        let step = cursor.next().await?;
        if step.done {
            return Ok(Value::Object(out));
        }
        let result: JsResult<()> = async {
            let Value::Object(entry) = &step.value else {
                return Err(type_error(
                    "Object.fromEntries expects [key, value] entry objects.",
                ));
            };
            // ECMAScript AddEntriesFromIterable: Get("0"), ToPropertyKey, Get("1").
            // The key may invoke program-defined toString/valueOf or remain a Symbol.
            let original_key = get(entry, &PropKey::str("0"))?;
            let primitive = to_primitive(&rt, &original_key, Hint::String, site).await?;
            let key = match primitive {
                // Pinned OpenCode v2.4.2's Psychoscript stringifies Symbol keys
                // inside Object.fromEntries; Modern preserves real Symbol keys.
                Value::Symbol(symbol)
                    if rt.compatibility == crate::codemode::CompatibilityProfile::OpenCodeV242 =>
                {
                    PropKey::str(symbol.description())
                }
                Value::Symbol(symbol) => PropKey::Sym(symbol),
                other => PropKey::Str(coerce_to_string(&other)),
            };
            define_data(&out, key, get(entry, &PropKey::str("1"))?);
            Ok(())
        }
        .await;
        preserve_consumer_error(&cursor, result).await?;
    }
}

// Object constructs identically with or without new, like JS.
pub fn object_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let construct = |rt: &Rt, args: &[Value]| -> JsResult<Value> {
        match arg(args, 0) {
            Value::Undefined | Value::Null => Ok(Value::Object(Obj::ordinary(&rt.builtins.object))),
            v @ Value::Object(_) => Ok(v),
            other => Err(type_error(format!(
                "Object({}) wrapper objects are not supported; use the primitive value directly.",
                other.js_typeof()
            ))),
        }
    };
    let object = constructor(
        &b.function,
        &b.object,
        "Object",
        1,
        NativeFn {
            call: Rc::new(move |rt, _, _, args| NResult::Ready(construct(rt, &args))),
            construct: Some(Rc::new(move |rt, _, args, _| {
                NResult::Ready(construct(rt, &args))
            })),
            callback: true,
        },
    );
    methods(
        &b.function,
        &object,
        vec![
            method("keys", 1, |rt, _, _, args| {
                NResult::Ready((|| {
                    let list: Vec<Value> = match &arg(&args, 0) {
                        Value::Tool(t) => rt
                            .tools
                            .keys(t.path())?
                            .into_iter()
                            .map(Value::from)
                            .collect(),
                        other => keys(&enumerable_source(rt, "Object.keys(...)", other, None)?)
                            .into_iter()
                            .map(Value::String)
                            .collect(),
                    };
                    Ok(Value::Object(Obj::array(&rt.builtins.array, list)))
                })())
            }),
            method("getOwnPropertyNames", 1, |rt, _, _, args| {
                NResult::Ready((|| {
                    let source = enumerable_source(
                        rt,
                        "Object.getOwnPropertyNames(...)",
                        &arg(&args, 0),
                        None,
                    )?;
                    let names = own_keys(&source)
                        .into_iter()
                        .filter_map(|key| match key {
                            PropKey::Str(name) => Some(Value::String(name)),
                            PropKey::Sym(_) => None,
                        })
                        .collect();
                    Ok(Value::Object(Obj::array(&rt.builtins.array, names)))
                })())
            }),
            method("getOwnPropertySymbols", 1, |rt, _, _, args| {
                NResult::Ready((|| {
                    let source = enumerable_source(
                        rt,
                        "Object.getOwnPropertySymbols(...)",
                        &arg(&args, 0),
                        None,
                    )?;
                    let symbols = own_keys(&source)
                        .into_iter()
                        .filter_map(|key| match key {
                            PropKey::Sym(symbol) => Some(Value::Symbol(symbol)),
                            PropKey::Str(_) => None,
                        })
                        .collect();
                    Ok(Value::Object(Obj::array(&rt.builtins.array, symbols)))
                })())
            }),
            method("getOwnPropertyDescriptor", 2, |rt, _, _, args| {
                NResult::Ready((|| {
                    let source = enumerable_source(
                        rt,
                        "Object.getOwnPropertyDescriptor(...)",
                        &arg(&args, 0),
                        None,
                    )?;
                    let key = property_key(&arg(&args, 1));
                    let Some(slot) = own(&source, &key) else {
                        return Ok(Value::Undefined);
                    };
                    let descriptor = Obj::ordinary(&rt.builtins.object);
                    match slot {
                        Slot::Data { attrs, .. } | Slot::LazyData { attrs, .. } => {
                            define_data(&descriptor, "value", get_own(&source, &key)?);
                            define_data(&descriptor, "writable", attrs.writable.into());
                            define_data(&descriptor, "enumerable", attrs.enumerable.into());
                            define_data(&descriptor, "configurable", attrs.configurable.into());
                        }
                        Slot::Accessor {
                            get,
                            set,
                            enumerable,
                            configurable,
                        } => {
                            let getter = get
                                .map(|getter| {
                                    Value::Object(fn_(
                                        &rt.builtins.function,
                                        &format!("get {}", key.display()),
                                        0,
                                        move |_, _, this, _| NResult::Ready(getter(&this)),
                                    ))
                                })
                                .unwrap_or(Value::Undefined);
                            let setter = set
                                .map(|setter| {
                                    Value::Object(fn_(
                                        &rt.builtins.function,
                                        &format!("set {}", key.display()),
                                        1,
                                        move |_, _, this, args| {
                                            NResult::Ready(
                                                setter(&this, arg(&args, 0))
                                                    .map(|_| Value::Undefined),
                                            )
                                        },
                                    ))
                                })
                                .unwrap_or(Value::Undefined);
                            define_data(&descriptor, "get", getter);
                            define_data(&descriptor, "set", setter);
                            define_data(&descriptor, "enumerable", enumerable.into());
                            define_data(&descriptor, "configurable", configurable.into());
                        }
                        Slot::JsAccessor {
                            get,
                            set,
                            enumerable,
                            configurable,
                        } => {
                            define_data(&descriptor, "get", get.unwrap_or(Value::Undefined));
                            define_data(&descriptor, "set", set.unwrap_or(Value::Undefined));
                            define_data(&descriptor, "enumerable", enumerable.into());
                            define_data(&descriptor, "configurable", configurable.into());
                        }
                    }
                    Ok(Value::Object(descriptor))
                })())
            }),
            method("values", 1, |rt, _, _, args| {
                NResult::Ready((|| {
                    let source = enumerable_source(rt, "Object.values(...)", &arg(&args, 0), None)?;
                    let list = entries(&source)?.into_iter().map(|(_, v)| v).collect();
                    Ok(Value::Object(Obj::array(&rt.builtins.array, list)))
                })())
            }),
            method("entries", 1, |rt, _, _, args| {
                NResult::Ready((|| {
                    let source =
                        enumerable_source(rt, "Object.entries(...)", &arg(&args, 0), None)?;
                    let list = entries(&source)?
                        .into_iter()
                        .map(|(k, v)| {
                            Value::Object(Obj::array(&rt.builtins.array, vec![Value::String(k), v]))
                        })
                        .collect();
                    Ok(Value::Object(Obj::array(&rt.builtins.array, list)))
                })())
            }),
            method("hasOwn", 2, |rt, _, _, args| {
                NResult::Ready(
                    enumerable_source(rt, "Object.hasOwn(...)", &arg(&args, 0), None)
                        .map(|o| Value::Bool(has_own(&o, &property_key(&arg(&args, 1))))),
                )
            }),
            method("is", 2, |_, _, _, args| {
                NResult::ok(arg(&args, 0).same_value(&arg(&args, 1)))
            }),
            method("assign", 2, |rt, _, _, args| {
                NResult::Ready(object_assign(rt, &args))
            }),
            method("fromEntries", 1, |rt, site, _, args| {
                NResult::future(object_from_entries(rt.clone(), arg(&args, 0), site))
            }),
            method("freeze", 1, |_, _, _, args| {
                NResult::Ready(restrict("freeze", arg(&args, 0)))
            }),
            method("seal", 1, |_, _, _, args| {
                NResult::Ready(restrict("seal", arg(&args, 0)))
            }),
            method("preventExtensions", 1, |_, _, _, args| {
                NResult::Ready(restrict("preventExtensions", arg(&args, 0)))
            }),
            method("isFrozen", 1, |_, _, _, args| {
                NResult::ok(integrity(&arg(&args, 0), true))
            }),
            method("isSealed", 1, |_, _, _, args| {
                NResult::ok(integrity(&arg(&args, 0), false))
            }),
            method("isExtensible", 1, |_, _, _, args| {
                NResult::ok(matches!(arg(&args, 0), Value::Object(o) if o.extensible()))
            }),
            method("getPrototypeOf", 1, |rt, _, _, args| {
                let v = arg(&args, 0);
                if let Value::Object(o) = &v {
                    return NResult::ok(o.proto().map(Value::Object).unwrap_or(Value::Null));
                }
                match rt.builtins.primitive_prototype(&v) {
                    Some(p) => NResult::ok(Value::Object(p.clone())),
                    None => NResult::err(type_error(format!(
                        "Object.getPrototypeOf cannot convert {} to an object.",
                        describe_value(&v)
                    ))),
                }
            }),
            method("create", 2, |_, _, _, args| {
                let proto = match arg(&args, 0) {
                    Value::Null => None,
                    Value::Object(o) => Some(o),
                    _ => {
                        return NResult::err(type_error(
                            "Object prototype may only be an Object or null.",
                        ));
                    }
                };
                if !arg(&args, 1).is_undefined() {
                    return NResult::err(type_error(
                        "Object.create property descriptors are not supported; assign the fields after creating the object.",
                    ));
                }
                NResult::ok(Value::Object(Obj::new(proto, ObjKind::Ordinary)))
            }),
        ],
    );
    define(
        &object,
        "groupBy",
        super::collections::group_by(rt, "Object"),
        HIDDEN,
    );
    methods(
        &b.function,
        &b.object,
        vec![
            method("hasOwnProperty", 1, |_, _, this, args| {
                NResult::Ready(
                    receiver(&this, "Object.prototype.hasOwnProperty", |_| true)
                        .map(|o| Value::Bool(has_own(&o, &property_key(&arg(&args, 0))))),
                )
            }),
            method("isPrototypeOf", 1, |_, _, this, args| {
                NResult::Ready(
                    receiver(&this, "Object.prototype.isPrototypeOf", |_| true)
                        .map(|o| Value::Bool(has_prototype(&arg(&args, 0), &o))),
                )
            }),
            method("propertyIsEnumerable", 1, |_, _, this, args| {
                NResult::Ready(
                    receiver(&this, "Object.prototype.propertyIsEnumerable", |_| true).map(|o| {
                        Value::Bool(
                            own(&o, &property_key(&arg(&args, 0)))
                                .map(|s| s.enumerable())
                                .unwrap_or(false),
                        )
                    }),
                )
            }),
            method("toString", 0, |_, _, this, _| {
                NResult::Ready((|| {
                    let tag = if let Value::Object(object) = &this {
                        match get(object, &PropKey::Sym(Sym::ToStringTag))? {
                            Value::String(name) => name.to_rust(),
                            _ => object.tag().to_string(),
                        }
                    } else {
                        class_tag(&this).to_string()
                    };
                    Ok(Value::from(format!("[object {tag}]")))
                })())
            }),
            method("toLocaleString", 0, |rt, site, this, _| {
                let rt = rt.clone();
                NResult::future(async move {
                    invoke(
                        &rt,
                        &this,
                        "toString",
                        "Object.prototype.toLocaleString",
                        site,
                    )
                    .await
                })
            }),
            method("valueOf", 0, |_, _, this, _| {
                if this.is_nullish() {
                    return NResult::err(type_error(
                        "Object.prototype.valueOf called on null or undefined.",
                    ));
                }
                NResult::ok(this)
            }),
        ],
    );
    Value::Object(object)
}

#[allow(dead_code)]
fn _sym(_: Sym, _: JsStr) {}

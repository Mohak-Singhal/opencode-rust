//! The `WeakMap` and `WeakSet` globals.

use super::map::fill_from_entries;
use super::weak_data;
use crate::interp::callback::apply_collection_callback;
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver, requires_new,
};
use crate::interp::iteration::{not_iterable, preserve_consumer_error};
use crate::interp::{Rt, describe_value, iteration};
use crate::object::{Obj, ObjKind, WeakData};
use crate::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

// CanBeHeldWeakly: only program objects; tool references are rebuilt on every access, so they could never be found
// again.
fn weak_key(value: &Value, label: &str) -> JsResult<Obj> {
    match value {
        Value::Object(o) => Ok(o.clone()),
        _ => Err(type_error(format!(
            "Invalid value used {label}: {} cannot be held weakly.",
            describe_value(value)
        ))),
    }
}

fn is_weak_map(o: &Obj) -> bool {
    matches!(o.kind(), ObjKind::WeakMap(_))
}

fn is_weak_set(o: &Obj) -> bool {
    matches!(o.kind(), ObjKind::WeakSet(_))
}

pub fn weak_map_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.weak_map.clone();
    let weak_map = constructor(
        &b.function,
        &proto,
        "WeakMap",
        0,
        NativeFn {
            call: requires_new("WeakMap"),
            construct: Some(Rc::new(|rt, site, args, new_target| {
                let target = Obj::new(
                    Some(prototype_from(&new_target, &rt.builtins.weak_map)),
                    ObjKind::WeakMap(RefCell::new(WeakData::default())),
                );
                let init = arg(&args, 0);
                if init.is_nullish() {
                    return NResult::ok(Value::Object(target));
                }
                let rt = rt.clone();
                NResult::future(async move {
                    let t = target.clone();
                    fill_from_entries(&rt, &init, "WeakMap", site, move |k, v| {
                        let key = weak_key(&k, "as weak map key")?;
                        weak_data(&t).borrow_mut().set(&key, v);
                        Ok(())
                    })
                    .await?;
                    Ok(Value::Object(target))
                })
            })),
            callback: true,
        },
    );
    let this_weak = |this: &Value, name: &str| {
        receiver(this, &format!("WeakMap.prototype.{name}"), is_weak_map)
    };
    methods(
        &b.function,
        &proto,
        vec![
            // Lookups pass any key through: a non-object is never present, as the spec requires.
            method("get", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "get"));
                NResult::ok(match arg(&args, 0) {
                    Value::Object(k) => weak_data(&target).borrow().get(&k).unwrap_or_default(),
                    _ => Value::Undefined,
                })
            }),
            method("has", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "has"));
                NResult::ok(match arg(&args, 0) {
                    Value::Object(k) => weak_data(&target).borrow().has(&k),
                    _ => false,
                })
            }),
            method("delete", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "delete"));
                NResult::ok(match arg(&args, 0) {
                    Value::Object(k) => weak_data(&target).borrow_mut().delete(&k),
                    _ => false,
                })
            }),
            method("set", 2, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "set"));
                let key = tri!(weak_key(&arg(&args, 0), "as weak map key"));
                weak_data(&target).borrow_mut().set(&key, arg(&args, 1));
                NResult::ok(this)
            }),
            method("getOrInsert", 2, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "getOrInsert"));
                let key = tri!(weak_key(&arg(&args, 0), "as weak map key"));
                let mut data = weak_data(&target).borrow_mut();
                if !data.has(&key) {
                    data.set(&key, arg(&args, 1));
                }
                NResult::ok(data.get(&key).unwrap_or_default())
            }),
            method("getOrInsertComputed", 2, move |rt, site, this, args| {
                let target = tri!(this_weak(&this, "getOrInsertComputed"));
                let key = tri!(weak_key(&arg(&args, 0), "as weak map key"));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 1),
                    "WeakMap.getOrInsertComputed"
                ));
                if let Some(existing) = weak_data(&target).borrow().get(&key) {
                    return NResult::ok(existing);
                }
                let rt = rt.clone();
                NResult::future(async move {
                    let value = apply(
                        &rt,
                        vec![Value::Object(key.clone())],
                        Value::Undefined,
                        site,
                    )
                    .await?;
                    weak_data(&target).borrow_mut().set(&key, value.clone());
                    Ok(value)
                })
            }),
        ],
    );
    Value::Object(weak_map)
}

pub fn weak_set_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.weak_set.clone();
    let weak_set = constructor(
        &b.function,
        &proto,
        "WeakSet",
        0,
        NativeFn {
            call: requires_new("WeakSet"),
            construct: Some(Rc::new(|rt, site, args, new_target| {
                let target = Obj::new(
                    Some(prototype_from(&new_target, &rt.builtins.weak_set)),
                    ObjKind::WeakSet(RefCell::new(WeakData::default())),
                );
                let init = arg(&args, 0);
                if init.is_nullish() {
                    return NResult::ok(Value::Object(target));
                }
                let rt = rt.clone();
                NResult::future(async move {
                    let cursor = iteration::iterate(&rt, &init, None, site).await?;
                    let Some(cursor) = cursor else {
                        return Err(not_iterable(&init));
                    };
                    loop {
                        let step = cursor.next().await?;
                        if step.done {
                            return Ok(Value::Object(target));
                        }
                        let added = weak_key(&step.value, "in weak set").map(|key| {
                            weak_data(&target).borrow_mut().set(&key, Value::Bool(true));
                        });
                        preserve_consumer_error(&cursor, added).await?;
                    }
                })
            })),
            callback: true,
        },
    );
    let this_weak = |this: &Value, name: &str| {
        receiver(this, &format!("WeakSet.prototype.{name}"), is_weak_set)
    };
    methods(
        &b.function,
        &proto,
        vec![
            method("has", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "has"));
                NResult::ok(match arg(&args, 0) {
                    Value::Object(k) => weak_data(&target).borrow().has(&k),
                    _ => false,
                })
            }),
            method("delete", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "delete"));
                NResult::ok(match arg(&args, 0) {
                    Value::Object(k) => weak_data(&target).borrow_mut().delete(&k),
                    _ => false,
                })
            }),
            method("add", 1, move |_, _, this, args| {
                let target = tri!(this_weak(&this, "add"));
                let key = tri!(weak_key(&arg(&args, 0), "in weak set"));
                weak_data(&target).borrow_mut().set(&key, Value::Bool(true));
                NResult::ok(this)
            }),
        ],
    );
    Value::Object(weak_set)
}

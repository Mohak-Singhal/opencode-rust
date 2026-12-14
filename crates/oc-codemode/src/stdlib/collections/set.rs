//! The `Set` global: construction, set-record handling and the set-algebra methods.

use super::map::for_each_entry;
use super::{entry_from, is_map, is_set, map_data, new_set, set_add};
use crate::interp::callback::{apply_collection_callback, is_supported_callback};
use crate::interp::coerce::to_primitive_number;
use crate::interp::errors::{JsResult, range_error, type_error};
use crate::interp::eval::call_value;
use crate::interp::function::{
    Method, NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver,
    requires_new,
};
use crate::interp::iteration::{MapCursor, Mode, iterate_direct, iterator_object, not_iterable};
use crate::interp::{Rt, Site, iteration};
use crate::object::{
    HIDDEN, MapData, Obj, ObjKind, define, define_accessor, get, get_str, js_accessor,
};
use crate::value::{PropKey, Sym, Value};
use std::cell::RefCell;
use std::rc::Rc;

fn construct_set(rt: &Rt, site: Site, init: Value, proto: Obj) -> NResult {
    let target = Obj::new(Some(proto), ObjKind::Set(RefCell::new(MapData::default())));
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
            set_add(&target, step.value);
        }
    })
}

/// GetSetRecord: the operand's size, `has`, and `keys`.
enum SetRecord {
    /// A built-in Set or Map, answered without program code.
    Builtin(Obj),
    Custom {
        source: Obj,
        size: f64,
        has: Value,
        keys: Value,
    },
}

impl SetRecord {
    fn size(&self) -> f64 {
        match self {
            SetRecord::Builtin(o) => map_data(o).borrow().size() as f64,
            SetRecord::Custom { size, .. } => *size,
        }
    }
    async fn has(&self, rt: &Rt, item: &Value, site: Site) -> JsResult<bool> {
        match self {
            SetRecord::Builtin(o) => Ok(map_data(o).borrow().has(item)),
            SetRecord::Custom { source, has, .. } => Ok(call_value(
                rt,
                has,
                Value::Object(source.clone()),
                vec![item.clone()],
                site,
            )
            .await?
            .truthy()),
        }
    }
    async fn keys(&self, rt: &Rt, name: &str, site: Site) -> JsResult<Vec<Value>> {
        match self {
            SetRecord::Builtin(o) => Ok(map_data(o)
                .borrow()
                .iter()
                .map(|(k, _)| k.clone())
                .collect()),
            SetRecord::Custom { source, keys, .. } => {
                let result =
                    call_value(rt, keys, Value::Object(source.clone()), Vec::new(), site).await?;
                let cursor = match &result {
                    Value::Object(o) if o.is_array() => {
                        iteration::ArrayCursor::cursor(rt, o.clone(), Mode::Values)
                    }
                    Value::Object(_) => iterate_direct(rt, &result, None, site)?,
                    _ => {
                        return Err(type_error(format!(
                            "Set.{name} expects 'keys' to return an iterator object."
                        )));
                    }
                };
                let mut items = Vec::new();
                loop {
                    let step = cursor.next().await?;
                    if step.done {
                        return Ok(items);
                    }
                    items.push(step.value);
                }
            }
        }
    }
}

async fn load_set_record(rt: &Rt, source: &Value, name: &str, site: Site) -> JsResult<SetRecord> {
    let Value::Object(o) = source else {
        return Err(type_error(format!("Set.{name} expects a Set-like object.")));
    };
    if is_set(o) || is_map(o) {
        return Ok(SetRecord::Builtin(o.clone()));
    }
    let size = to_primitive_number(
        rt,
        &get_set_record_property(rt, o, "size", site).await?,
        site,
    )
    .await?;
    if size.is_nan() {
        return Err(type_error(format!(
            "Set.{name} received a Set-like object with an invalid size."
        )));
    }
    // 2.3.0 compares the size as read, so -0.5 is negative too.
    if size < 0.0 {
        return Err(range_error(format!(
            "Set.{name} received a Set-like object with a negative size."
        )));
    }
    let has = get_set_record_property(rt, o, "has", site).await?;
    let keys = get_set_record_property(rt, o, "keys", site).await?;
    if !is_supported_callback(&has) || !is_supported_callback(&keys) {
        return Err(type_error(format!(
            "Set.{name} expects callable 'has' and 'keys' methods."
        )));
    }
    Ok(SetRecord::Custom {
        source: o.clone(),
        size: size.trunc().max(0.0),
        has,
        keys,
    })
}

async fn get_set_record_property(rt: &Rt, source: &Obj, name: &str, site: Site) -> JsResult<Value> {
    if let Some((getter, _)) = js_accessor(source, &PropKey::str(name)) {
        return match getter {
            Some(getter) => {
                call_value(rt, &getter, Value::Object(source.clone()), Vec::new(), site).await
            }
            None => Ok(Value::Undefined),
        };
    }
    get_str(source, name)
}

fn copy_set(rt: &Rt, target: &Obj) -> Obj {
    let result = new_set(rt);
    for (k, _) in map_data(target).borrow().iter() {
        set_add(&result, k.clone());
    }
    result
}

async fn set_operation(
    rt: Rt,
    target: Obj,
    name: &'static str,
    source: Value,
    site: Site,
) -> JsResult<Value> {
    let other = load_set_record(&rt, &source, name, site).await?;
    // The operand's size is read once, when its record is loaded. Its keys are read in one go: a built-in operand is
    // never changed while they are visited, and a Set-like operand's `keys()` is drained before any is visited.
    let other_size = other.size();
    let target_size = || map_data(&target).borrow().size() as f64;
    match name {
        "union" => {
            let result = copy_set(&rt, &target);
            for item in other.keys(&rt, name, site).await? {
                set_add(&result, item);
            }
            Ok(Value::Object(result))
        }
        "intersection" => {
            let result = new_set(&rt);
            if target_size() <= other_size {
                let mut position = 0;
                while let Some((i, item, _)) = entry_from(&target, position) {
                    position = i + 1;
                    if other.has(&rt, &item, site).await? {
                        set_add(&result, item);
                    }
                }
                return Ok(Value::Object(result));
            }
            for item in other.keys(&rt, name, site).await? {
                if map_data(&target).borrow().has(&item) {
                    set_add(&result, item);
                }
            }
            Ok(Value::Object(result))
        }
        "difference" => {
            let result = copy_set(&rt, &target);
            if target_size() <= other_size {
                let mut position = 0;
                while let Some((i, item, _)) = entry_from(&result, position) {
                    position = i + 1;
                    if other.has(&rt, &item, site).await? {
                        map_data(&result).borrow_mut().delete(&item);
                    }
                }
                return Ok(Value::Object(result));
            }
            for item in other.keys(&rt, name, site).await? {
                map_data(&result).borrow_mut().delete(&item);
            }
            Ok(Value::Object(result))
        }
        "symmetricDifference" => {
            let result = copy_set(&rt, &target);
            for item in other.keys(&rt, name, site).await? {
                if map_data(&target).borrow().has(&item) {
                    map_data(&result).borrow_mut().delete(&item);
                } else {
                    set_add(&result, item);
                }
            }
            Ok(Value::Object(result))
        }
        "isSubsetOf" => {
            if target_size() > other_size {
                return Ok(Value::Bool(false));
            }
            let mut position = 0;
            while let Some((i, item, _)) = entry_from(&target, position) {
                position = i + 1;
                if !other.has(&rt, &item, site).await? {
                    return Ok(Value::Bool(false));
                }
            }
            Ok(Value::Bool(true))
        }
        "isSupersetOf" => {
            if target_size() < other_size {
                return Ok(Value::Bool(false));
            }
            for item in other.keys(&rt, name, site).await? {
                if !map_data(&target).borrow().has(&item) {
                    return Ok(Value::Bool(false));
                }
            }
            Ok(Value::Bool(true))
        }
        _ => {
            if target_size() <= other_size {
                let mut position = 0;
                while let Some((i, item, _)) = entry_from(&target, position) {
                    position = i + 1;
                    if other.has(&rt, &item, site).await? {
                        return Ok(Value::Bool(false));
                    }
                }
                return Ok(Value::Bool(true));
            }
            for item in other.keys(&rt, name, site).await? {
                if map_data(&target).borrow().has(&item) {
                    return Ok(Value::Bool(false));
                }
            }
            Ok(Value::Bool(true))
        }
    }
}

fn this_set(this: &Value, name: &str) -> JsResult<Obj> {
    receiver(this, &format!("Set.prototype.{name}"), is_set)
}

fn operation(name: &'static str) -> Method {
    method(name, 1, move |rt, site, this, args| {
        let target = tri!(this_set(&this, name));
        NResult::future(set_operation(rt.clone(), target, name, arg(&args, 0), site))
    })
}

pub fn set_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.set.clone();
    let set = constructor(
        &b.function,
        &proto,
        "Set",
        0,
        NativeFn {
            call: requires_new("Set"),
            construct: Some(Rc::new(|rt, site, args, new_target| {
                construct_set(
                    rt,
                    site,
                    arg(&args, 0),
                    prototype_from(&new_target, &rt.builtins.set),
                )
            })),
            callback: true,
        },
    );
    define_accessor(
        &proto,
        "size",
        Some(Rc::new(|this: &Value| {
            let target = receiver(this, "Set.prototype.size", is_set)?;
            Ok(Value::Number(map_data(&target).borrow().size() as f64))
        })),
        None,
    );
    methods(
        &b.function,
        &proto,
        vec![
            method("has", 1, |_, _, this, args| {
                let target = tri!(this_set(&this, "has"));
                NResult::ok(map_data(&target).borrow().has(&arg(&args, 0)))
            }),
            method("add", 1, |_, _, this, args| {
                let target = tri!(this_set(&this, "add"));
                set_add(&target, arg(&args, 0));
                NResult::ok(Value::Object(target))
            }),
            method("delete", 1, |_, _, this, args| {
                let target = tri!(this_set(&this, "delete"));
                NResult::ok(map_data(&target).borrow_mut().delete(&arg(&args, 0)))
            }),
            method("clear", 0, |_, _, this, _| {
                let target = tri!(this_set(&this, "clear"));
                map_data(&target).borrow_mut().clear();
                NResult::ok(Value::Undefined)
            }),
            method("keys", 0, |rt, _, this, _| {
                let target = tri!(this_set(&this, "keys"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Values),
                ))
            }),
            method("values", 0, |rt, _, this, _| {
                let target = tri!(this_set(&this, "values"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Values),
                ))
            }),
            method("entries", 0, |rt, _, this, _| {
                let target = tri!(this_set(&this, "entries"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Entries),
                ))
            }),
            method("forEach", 1, |rt, site, this, args| {
                let target = tri!(this_set(&this, "forEach"));
                let apply = tri!(apply_collection_callback(&arg(&args, 0), "Set.forEach"));
                let this_arg = arg(&args, 1);
                let rt = rt.clone();
                NResult::future(async move {
                    for_each_entry(&rt, &target, &apply, &this_arg, site, true).await
                })
            }),
            operation("union"),
            operation("intersection"),
            operation("difference"),
            operation("symmetricDifference"),
            operation("isSubsetOf"),
            operation("isSupersetOf"),
            operation("isDisjointFrom"),
        ],
    );
    let values = get(&proto, &PropKey::str("values")).unwrap_or_default();
    define(&proto, PropKey::Sym(Sym::Iterator), values, HIDDEN);
    Value::Object(set)
}

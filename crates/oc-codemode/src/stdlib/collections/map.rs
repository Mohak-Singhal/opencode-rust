//! The `Map` global: construction from entries and the `Map.prototype` methods.

use super::group_by::group_by;
use super::{entry_from, is_map, map_data, normalize};
use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver, requires_new,
};
use crate::interp::iteration::{
    MapCursor, Mode, iterator_object, not_iterable, preserve_consumer_error,
};
use crate::interp::{Rt, Site, iteration};
use crate::object::{HIDDEN, MapData, Obj, ObjKind, define, define_accessor, get, get_own};
use crate::value::{PropKey, Sym, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// Shared constructor loop for Map and WeakMap: `[key, value]` entry objects from a synchronous iterable.
pub(super) async fn fill_from_entries(
    rt: &Rt,
    init: &Value,
    label: &str,
    site: Site,
    mut insert: impl FnMut(Value, Value) -> JsResult<()>,
) -> JsResult<()> {
    let cursor = iteration::iterate(rt, init, None, site).await?;
    let Some(cursor) = cursor else {
        return Err(not_iterable(init));
    };
    loop {
        let step = cursor.next().await?;
        if step.done {
            return Ok(());
        }
        let result = (|| {
            let Value::Object(entry) = &step.value else {
                return Err(type_error(format!(
                    "new {label}(...) expects [key, value] pairs as entry objects."
                )));
            };
            let key = get_own(entry, &PropKey::str("0"))?;
            let value = get_own(entry, &PropKey::str("1"))?;
            insert(key, value)
        })();
        preserve_consumer_error(&cursor, result).await?;
    }
}

fn construct_map(rt: &Rt, site: Site, init: Value, proto: Obj) -> NResult {
    let target = Obj::new(Some(proto), ObjKind::Map(RefCell::new(MapData::default())));
    if init.is_nullish() {
        return NResult::ok(Value::Object(target));
    }
    let rt = rt.clone();
    NResult::future(async move {
        let t = target.clone();
        fill_from_entries(&rt, &init, "Map", site, move |k, v| {
            map_data(&t).borrow_mut().set(k, v);
            Ok(())
        })
        .await?;
        Ok(Value::Object(target))
    })
}

/// A live Map/Set walk calling `visit(key, value)` for each entry, as `forEach` does.
pub(super) async fn for_each_entry(
    rt: &Rt,
    target: &Obj,
    apply: &Callback,
    this_arg: &Value,
    site: Site,
    set: bool,
) -> JsResult<Value> {
    let mut position = 0;
    while let Some((i, key, value)) = entry_from(target, position) {
        position = i + 1;
        let value = if set { key.clone() } else { value };
        apply(
            rt,
            vec![value, key, Value::Object(target.clone())],
            this_arg.clone(),
            site,
        )
        .await?;
    }
    Ok(Value::Undefined)
}

pub fn map_global(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.map.clone();
    let map = constructor(
        &b.function,
        &proto,
        "Map",
        0,
        NativeFn {
            call: requires_new("Map"),
            construct: Some(Rc::new(|rt, site, args, new_target| {
                construct_map(
                    rt,
                    site,
                    arg(&args, 0),
                    prototype_from(&new_target, &rt.builtins.map),
                )
            })),
            callback: true,
        },
    );
    define(&map, "groupBy", group_by(rt, "Map"), HIDDEN);
    let this_map =
        |this: &Value, name: &str| receiver(this, &format!("Map.prototype.{name}"), is_map);
    define_accessor(
        &proto,
        "size",
        Some(Rc::new(|this: &Value| {
            let target = receiver(this, "Map.prototype.size", is_map)?;
            Ok(Value::Number(map_data(&target).borrow().size() as f64))
        })),
        None,
    );
    methods(
        &b.function,
        &proto,
        vec![
            method("get", 1, move |_, _, this, args| {
                let target = tri!(this_map(&this, "get"));
                NResult::ok(
                    map_data(&target)
                        .borrow()
                        .get(&arg(&args, 0))
                        .cloned()
                        .unwrap_or_default(),
                )
            }),
            method("has", 1, move |_, _, this, args| {
                let target = tri!(this_map(&this, "has"));
                NResult::ok(map_data(&target).borrow().has(&arg(&args, 0)))
            }),
            method("set", 2, move |_, _, this, args| {
                let target = tri!(this_map(&this, "set"));
                map_data(&target)
                    .borrow_mut()
                    .set(arg(&args, 0), arg(&args, 1));
                NResult::ok(Value::Object(target))
            }),
            method("getOrInsert", 2, move |_, _, this, args| {
                let target = tri!(this_map(&this, "getOrInsert"));
                let key = arg(&args, 0);
                let mut data = map_data(&target).borrow_mut();
                if !data.has(&key) {
                    data.set(key.clone(), arg(&args, 1));
                }
                NResult::ok(data.get(&key).cloned().unwrap_or_default())
            }),
            method("getOrInsertComputed", 2, move |rt, site, this, args| {
                let target = tri!(this_map(&this, "getOrInsertComputed"));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 1),
                    "Map.getOrInsertComputed"
                ));
                let key = arg(&args, 0);
                if let Some(existing) = map_data(&target).borrow().get(&key) {
                    return NResult::ok(existing.clone());
                }
                let rt = rt.clone();
                NResult::future(async move {
                    // The callback sees the stored key (-0 is +0) and its result wins over anything it inserted itself.
                    let value =
                        apply(&rt, vec![normalize(key.clone())], Value::Undefined, site).await?;
                    map_data(&target).borrow_mut().set(key, value.clone());
                    Ok(value)
                })
            }),
            method("delete", 1, move |_, _, this, args| {
                let target = tri!(this_map(&this, "delete"));
                NResult::ok(map_data(&target).borrow_mut().delete(&arg(&args, 0)))
            }),
            method("clear", 0, move |_, _, this, _| {
                let target = tri!(this_map(&this, "clear"));
                map_data(&target).borrow_mut().clear();
                NResult::ok(Value::Undefined)
            }),
            method("keys", 0, move |rt, _, this, _| {
                let target = tri!(this_map(&this, "keys"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Keys),
                ))
            }),
            method("values", 0, move |rt, _, this, _| {
                let target = tri!(this_map(&this, "values"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Values),
                ))
            }),
            method("entries", 0, move |rt, _, this, _| {
                let target = tri!(this_map(&this, "entries"));
                NResult::ok(iterator_object(
                    rt,
                    MapCursor::cursor(rt, target, Mode::Entries),
                ))
            }),
            method("forEach", 1, move |rt, site, this, args| {
                let target = tri!(this_map(&this, "forEach"));
                let apply = tri!(apply_collection_callback(&arg(&args, 0), "Map.forEach"));
                let this_arg = arg(&args, 1);
                let rt = rt.clone();
                NResult::future(async move {
                    for_each_entry(&rt, &target, &apply, &this_arg, site, false).await
                })
            }),
        ],
    );
    let entries = get(&proto, &PropKey::str("entries")).unwrap_or_default();
    define(&proto, PropKey::Sym(Sym::Iterator), entries, HIDDEN);
    Value::Object(map)
}

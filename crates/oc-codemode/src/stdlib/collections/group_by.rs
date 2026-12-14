//! `Map.groupBy` and `Object.groupBy`.

use super::map_data;
use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::coerce::{coerce_to_string, to_primitive_string};
use crate::interp::errors::{JsResult, invalid_data, type_error};
use crate::interp::function::{NResult, arg, fn_};
use crate::interp::iteration::{not_iterable, preserve_consumer_error};
use crate::interp::references::is_opaque;
use crate::interp::{Rt, Site, describe_value, iteration};
use crate::object::{MapData, Obj, ObjKind, define_data, get_own};
use crate::value::{JsStr, PropKey, Value};
use std::cell::RefCell;

async fn coerce_group_by_property_key(rt: &Rt, value: Value, site: Site) -> JsResult<JsStr> {
    if let Value::Object(o) = &value
        && o.is_promise()
    {
        return Ok(coerce_to_string(&value));
    }
    if is_opaque(&value) {
        return Err(invalid_data(format!(
            "Object.groupBy callback must return a data value, received {}.",
            describe_value(&value)
        )));
    }
    to_primitive_string(rt, &value, site).await
}

async fn group_by_run(
    rt: Rt,
    namespace: &'static str,
    source: Value,
    apply: Callback,
    site: Site,
) -> JsResult<Value> {
    let cursor = iteration::iterate(&rt, &source, None, site).await?;
    let Some(cursor) = cursor else {
        return Err(not_iterable(&source));
    };
    let mut index = 0usize;
    if namespace == "Map" {
        let result = Obj::new(
            Some(rt.builtins.map.clone()),
            ObjKind::Map(RefCell::new(MapData::default())),
        );
        loop {
            let step = cursor.next().await?;
            if step.done {
                return Ok(Value::Object(result));
            }
            let item = step.value;
            let called = apply(
                &rt,
                vec![item.clone(), Value::Number(index as f64)],
                Value::Undefined,
                site,
            )
            .await;
            let key = preserve_consumer_error(&cursor, called).await?;
            let group = map_data(&result).borrow().get(&key).cloned();
            match group {
                Some(Value::Object(g)) => {
                    if let Some(a) = g.array_data() {
                        a.borrow_mut().items.push(Some(item));
                    }
                }
                _ => map_data(&result).borrow_mut().set(
                    key,
                    Value::Object(Obj::array(&rt.builtins.array, vec![item])),
                ),
            }
            index += 1;
        }
    }
    // Object.groupBy returns a null-prototype object, so group names never collide with inherited methods.
    let result = Obj::new(None, ObjKind::Ordinary);
    loop {
        let step = cursor.next().await?;
        if step.done {
            return Ok(Value::Object(result));
        }
        let item = step.value;
        let keyed = async {
            let value = apply(
                &rt,
                vec![item.clone(), Value::Number(index as f64)],
                Value::Undefined,
                site,
            )
            .await?;
            coerce_group_by_property_key(&rt, value, site).await
        }
        .await;
        let key = preserve_consumer_error(&cursor, keyed).await?;
        let key = PropKey::Str(key);
        match get_own(&result, &key)? {
            Value::Object(g) if g.is_array() => {
                if let Some(a) = g.array_data() {
                    a.borrow_mut().items.push(Some(item));
                }
            }
            _ => define_data(
                &result,
                key,
                Value::Object(Obj::array(&rt.builtins.array, vec![item])),
            ),
        }
        index += 1;
    }
}

/// `Map.groupBy` and `Object.groupBy`: the same iteration, keyed into a Map or a data object.
pub fn group_by(rt: &Rt, namespace: &str) -> Value {
    let namespace: &'static str = if namespace == "Map" { "Map" } else { "Object" };
    Value::Object(fn_(
        &rt.builtins.function,
        "groupBy",
        2,
        move |rt, site, _, args| {
            let source = arg(&args, 0);
            if source.is_nullish() {
                return NResult::err(type_error(format!(
                    "{namespace}.groupBy expects an iterable collection."
                )));
            }
            let apply = tri!(apply_collection_callback(
                &arg(&args, 1),
                &format!("{namespace}.groupBy")
            ));
            NResult::future(group_by_run(rt.clone(), namespace, source, apply, site))
        },
    ))
}

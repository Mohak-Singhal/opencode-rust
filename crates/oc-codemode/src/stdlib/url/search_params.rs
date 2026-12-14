//! `URLSearchParams`: reading name/value pairs (shared with `Headers`), construction, iteration, and the
//! `URLSearchParams` global.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::{SearchParams, compare_utf16, parse_query};
use crate::interp::callback::apply_collection_callback;
use crate::interp::coerce::{coerce_to_string, to_primitive_string};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, method, methods, prototype_from, receiver, requires_new,
};
use crate::interp::iteration::{
    Cursor, Mode, Step, iterate, iterator_object, preserve_consumer_error,
};
use crate::interp::references::is_runtime_reference;
use crate::interp::{Rt, Site};
use crate::object;
use crate::object::{Getter, HIDDEN, Obj, ObjKind, define, define_accessor, get};
use crate::value::{JsStr, PropKey, Sym, Value};

// ---------------------------------------------------------------------------------------------------------------
// Pairs (shared with Headers)

async fn read_pair(rt: &Rt, value: &Value, label: &str, site: Site) -> JsResult<Vec<JsStr>> {
    let Some(cursor) = iterate(rt, value, None, site).await? else {
        return Err(type_error(format!(
            "{label} expects iterable [name, value] pairs."
        )));
    };
    let mut items = Vec::new();
    loop {
        let step = cursor.next().await?;
        if step.done {
            return Ok(items);
        }
        // `String(item)`, as upstream 2.3.0's program-code pair reader converts it: an object's toString runs.
        let text = crate::interp::coerce::to_primitive_string(rt, &step.value, site).await;
        items.push(preserve_consumer_error(&cursor, text).await?);
    }
}

/// Reads a synchronous iterable of `[name, value]` pairs as strings; `None` when `init` is not iterable. As in
/// WebIDL, the whole sequence is converted before any pair's length is checked.
pub async fn read_pairs(
    rt: &Rt,
    init: &Value,
    label: &str,
    site: Site,
) -> JsResult<Option<Vec<(JsStr, JsStr)>>> {
    let Some(cursor) = iterate(rt, init, None, site).await? else {
        return Ok(None);
    };
    let mut pairs: Vec<Vec<JsStr>> = Vec::new();
    loop {
        let step = cursor.next().await?;
        if step.done {
            break;
        }
        let pair = read_pair(rt, &step.value, label, site).await;
        pairs.push(preserve_consumer_error(&cursor, pair).await?);
    }
    if pairs.iter().any(|p| p.len() != 2) {
        return Err(type_error(format!(
            "{label} expects iterable [name, value] pairs."
        )));
    }
    Ok(Some(
        pairs
            .into_iter()
            .map(|mut p| {
                let value = p.pop().unwrap_or_else(JsStr::empty);
                let name = p.pop().unwrap_or_else(JsStr::empty);
                (name, value)
            })
            .collect(),
    ))
}

// ---------------------------------------------------------------------------------------------------------------
// URLSearchParams

fn parse_init(text: &str) -> Vec<(String, String)> {
    parse_query(text.strip_prefix('?').unwrap_or(text))
}

async fn construct_search_params(rt: Rt, init: Value, proto: Obj, site: Site) -> JsResult<Value> {
    let wrap = |list: Vec<(String, String)>| {
        Value::Object(Obj::new(
            Some(proto.clone()),
            ObjKind::URLSearchParams(SearchParams::new(list)),
        ))
    };
    if let Some(pairs) = read_pairs(&rt, &init, "new URLSearchParams(...)", site).await? {
        return Ok(wrap(
            pairs
                .into_iter()
                .map(|(k, v)| (k.to_rust(), v.to_rust()))
                .collect(),
        ));
    }
    if is_runtime_reference(&init) {
        return Err(type_error(
            "new URLSearchParams(...) expects a query string, data object, or synchronous iterable pairs.",
        ));
    }
    let Value::Object(o) = &init else {
        return Err(type_error(
            "new URLSearchParams(...) expects a query string, data object, iterable pairs, or URLSearchParams.",
        ));
    };
    if object::enumerable_keys(o)
        .iter()
        .any(|key| matches!(key, PropKey::Sym(_)))
    {
        return Err(type_error("Cannot convert a symbol to a string"));
    }
    let mut list = Vec::new();
    for (key, value) in crate::interp::eval::enumerable_string_entries(&rt, o, site).await? {
        let value = if rt.compatibility == crate::codemode::CompatibilityProfile::OpenCodeV242 {
            coerce_to_string(&value)
        } else {
            to_primitive_string(&rt, &value, site).await?
        };
        list.push((key.to_rust(), value.to_rust()));
    }
    Ok(wrap(list))
}

fn params_receiver(this: &Value, name: &str) -> JsResult<Rc<SearchParams>> {
    let o = receiver(this, &format!("URLSearchParams.prototype.{name}"), |o| {
        matches!(o.kind(), ObjKind::URLSearchParams(_))
    })?;
    match o.kind() {
        ObjKind::URLSearchParams(p) => Ok(p.clone()),
        _ => unreachable!("receiver checked"),
    }
}

fn require_args(name: &str, args: &[Value], count: usize) -> JsResult<()> {
    if args.len() < count {
        return Err(type_error(format!(
            "URLSearchParams.{name} requires {count} argument{}.",
            if count == 1 { "" } else { "s" }
        )));
    }
    Ok(())
}

fn text_arg(args: &[Value], index: usize) -> String {
    coerce_to_string(&arg(args, index)).to_rust()
}

/// A live iterator over a parameter list: reads by index each step, finishing for good once exhausted.
struct ParamsCursor {
    params: RefCell<Option<Rc<SearchParams>>>,
    index: Cell<usize>,
    mode: Mode,
    array_proto: Obj,
}

impl Cursor for ParamsCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        let step = (|| {
            let params = self.params.borrow().clone()?;
            let i = self.index.get();
            let entry = params.list.borrow().get(i).cloned();
            let Some((name, value)) = entry else {
                *self.params.borrow_mut() = None;
                return None;
            };
            self.index.set(i + 1);
            Some(match self.mode {
                Mode::Keys => Value::from(name),
                Mode::Values => Value::from(value),
                Mode::Entries => Value::Object(Obj::array(
                    &self.array_proto,
                    vec![Value::from(name), Value::from(value)],
                )),
            })
        })();
        let step = match step {
            Some(v) => Step::value(v),
            None => Step::done(),
        };
        Box::pin(std::future::ready(Ok(step)))
    }
    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new(self.params.borrow_mut().take())
    }
}

pub fn params_cursor(rt: &Rt, params: Rc<SearchParams>, mode: Mode) -> Rc<dyn Cursor> {
    Rc::new(ParamsCursor {
        params: RefCell::new(Some(params)),
        index: Cell::new(0),
        mode,
        array_proto: rt.builtins.array.clone(),
    })
}

pub fn url_search_params_global(rt: &Rt) -> Value {
    let proto = rt.builtins.url_search_params.clone();
    let fp = rt.builtins.function.clone();
    let construct_proto = proto.clone();
    let ctor = constructor(
        &fp,
        &proto,
        "URLSearchParams",
        0,
        NativeFn {
            call: requires_new("URLSearchParams"),
            construct: Some(Rc::new(move |rt, site, args, new_target| {
                let into = prototype_from(&new_target, &construct_proto);
                let init = arg(&args, 0);
                let wrap = |list| {
                    NResult::ok(Value::Object(Obj::new(
                        Some(into.clone()),
                        ObjKind::URLSearchParams(SearchParams::new(list)),
                    )))
                };
                match &init {
                    Value::Undefined => wrap(Vec::new()),
                    Value::Object(o) if matches!(o.kind(), ObjKind::URLSearchParams(_)) => {
                        let ObjKind::URLSearchParams(p) = o.kind() else {
                            unreachable!()
                        };
                        wrap(p.pairs())
                    }
                    Value::String(s) => wrap(parse_init(&s.to_rust())),
                    Value::Null | Value::Number(_) | Value::Bool(_) => {
                        wrap(parse_init(&coerce_to_string(&init).to_rust()))
                    }
                    _ => NResult::future(construct_search_params(rt.clone(), init, into, site)),
                }
            })),
            callback: true,
        },
    );

    let size: Getter = Rc::new(|this| {
        Ok(Value::Number(
            params_receiver(this, "size")?.list.borrow().len() as f64,
        ))
    });
    define_accessor(&proto, "size", Some(size), None);
    methods(
        &fp,
        &proto,
        vec![
            method("append", 2, |_, _, this, args| {
                NResult::from((|| {
                    require_args("append", &args, 2)?;
                    let p = params_receiver(&this, "append")?;
                    p.list
                        .borrow_mut()
                        .push((text_arg(&args, 0), text_arg(&args, 1)));
                    p.update();
                    Ok(Value::Undefined)
                })())
            }),
            method("delete", 1, |_, _, this, args| {
                NResult::from((|| {
                    require_args("delete", &args, 1)?;
                    let p = params_receiver(&this, "delete")?;
                    let name = text_arg(&args, 0);
                    let value = if arg(&args, 1).is_undefined() {
                        None
                    } else {
                        Some(text_arg(&args, 1))
                    };
                    p.list
                        .borrow_mut()
                        .retain(|(k, v)| !(*k == name && value.as_ref().is_none_or(|x| x == v)));
                    p.update();
                    Ok(Value::Undefined)
                })())
            }),
            method("get", 1, |_, _, this, args| {
                NResult::from((|| {
                    require_args("get", &args, 1)?;
                    let p = params_receiver(&this, "get")?;
                    let name = text_arg(&args, 0);
                    let found = p
                        .list
                        .borrow()
                        .iter()
                        .find(|(k, _)| *k == name)
                        .map(|(_, v)| v.clone());
                    Ok(found.map(Value::from).unwrap_or(Value::Null))
                })())
            }),
            method("getAll", 1, move |rt, _, this, args| {
                NResult::from((|| {
                    require_args("getAll", &args, 1)?;
                    let p = params_receiver(&this, "getAll")?;
                    let name = text_arg(&args, 0);
                    let values: Vec<Value> = p
                        .list
                        .borrow()
                        .iter()
                        .filter(|(k, _)| *k == name)
                        .map(|(_, v)| Value::from(v.clone()))
                        .collect();
                    Ok(Value::Object(Obj::array(&rt.builtins.array, values)))
                })())
            }),
            method("has", 1, |_, _, this, args| {
                NResult::from((|| {
                    require_args("has", &args, 1)?;
                    let p = params_receiver(&this, "has")?;
                    let name = text_arg(&args, 0);
                    let value = if arg(&args, 1).is_undefined() {
                        None
                    } else {
                        Some(text_arg(&args, 1))
                    };
                    let found = p
                        .list
                        .borrow()
                        .iter()
                        .any(|(k, v)| *k == name && value.as_ref().is_none_or(|x| x == v));
                    Ok(Value::Bool(found))
                })())
            }),
            method("set", 2, |_, _, this, args| {
                NResult::from((|| {
                    require_args("set", &args, 2)?;
                    let p = params_receiver(&this, "set")?;
                    let (name, value) = (text_arg(&args, 0), text_arg(&args, 1));
                    {
                        let mut list = p.list.borrow_mut();
                        match list.iter().position(|(k, _)| *k == name) {
                            Some(first) => {
                                list[first].1 = value;
                                let mut index = 0;
                                list.retain(|(k, _)| {
                                    let keep = index <= first || *k != name;
                                    index += 1;
                                    keep
                                });
                            }
                            None => list.push((name, value)),
                        }
                    }
                    p.update();
                    Ok(Value::Undefined)
                })())
            }),
            method("sort", 0, |_, _, this, _| {
                NResult::from((|| {
                    let p = params_receiver(&this, "sort")?;
                    p.list
                        .borrow_mut()
                        .sort_by(|a, b| compare_utf16(&a.0, &b.0));
                    p.update();
                    Ok(Value::Undefined)
                })())
            }),
            method("keys", 0, |rt, _, this, _| {
                NResult::from(
                    params_receiver(&this, "keys")
                        .map(|p| iterator_object(rt, params_cursor(rt, p, Mode::Keys))),
                )
            }),
            method("values", 0, |rt, _, this, _| {
                NResult::from(
                    params_receiver(&this, "values")
                        .map(|p| iterator_object(rt, params_cursor(rt, p, Mode::Values))),
                )
            }),
            method("entries", 0, |rt, _, this, _| {
                NResult::from(
                    params_receiver(&this, "entries")
                        .map(|p| iterator_object(rt, params_cursor(rt, p, Mode::Entries))),
                )
            }),
            method("toString", 0, |_, _, this, _| {
                NResult::from(
                    params_receiver(&this, "toString").map(|p| Value::from(p.serialize())),
                )
            }),
            method("forEach", 1, move |rt, site, this, args| {
                let prepared = (|| {
                    require_args("forEach", &args, 1)?;
                    let p = params_receiver(&this, "forEach")?;
                    let apply =
                        apply_collection_callback(&arg(&args, 0), "URLSearchParams.forEach")?;
                    Ok((p, apply))
                })();
                let (p, apply) = match prepared {
                    Ok(v) => v,
                    Err(e) => return NResult::err(e),
                };
                let rt = rt.clone();
                let this_arg = arg(&args, 1);
                NResult::future(async move {
                    let snapshot = p.pairs();
                    for (name, value) in snapshot {
                        apply(
                            &rt,
                            vec![Value::from(value), Value::from(name), this.clone()],
                            this_arg.clone(),
                            site,
                        )
                        .await?;
                    }
                    Ok(Value::Undefined)
                })
            }),
        ],
    );
    let entries_fn = get(&proto, &PropKey::str("entries")).unwrap_or_default();
    define(&proto, PropKey::Sym(Sym::Iterator), entries_fn, HIDDEN);
    Value::Object(ctor)
}

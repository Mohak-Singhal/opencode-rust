//! `Iterator` global construction (`iterator_globals`; extracted from
//! `iterator.rs`, re-exported at `iterator::iterator_globals`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::{
    Close, Pull, deferred_direct, flattenable, guarded, helper, limit, method_name, next_index,
    source_close,
};
use crate::interp::Rt;
use crate::interp::callback::apply_collection_callback;
use crate::interp::errors::type_error;
use crate::interp::function::{
    NResult, NativeFn, arg, constructor, fn_, method, methods, receiver, requires_new,
};
use crate::interp::iteration::{CursorRef, Step, iter_result};
use crate::object::{HIDDEN, Obj, ObjKind, define, has_prototype};
use crate::value::Value;

pub fn iterator_globals(rt: &Rt) -> Value {
    let b = &rt.builtins;
    let proto = b.iterator.clone();
    methods(
        &b.function,
        &proto,
        vec![
            method("next", 0, |rt, _, this, _| {
                let target = tri!(receiver(&this, &method_name("next"), |o| matches!(
                    o.kind(),
                    ObjKind::Iterator(_)
                )));
                let ObjKind::Iterator(cursor) = target.kind() else {
                    unreachable!()
                };
                let (rt, cursor) = (rt.clone(), cursor.clone());
                NResult::future(async move {
                    let step = cursor.next().await?;
                    Ok(iter_result(&rt, step.value, step.done))
                })
            }),
            method("map", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = Rc::new(tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("map")
                )));
                let counter = Rc::new(Cell::new(0usize));
                let (rt2, src) = (rt.clone(), source.clone());
                let pull: Pull = Rc::new(move || {
                    let (rt, source, apply, counter) =
                        (rt2.clone(), src.clone(), apply.clone(), counter.clone());
                    Box::pin(async move {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Step::done());
                        }
                        let mapped = apply(
                            &rt,
                            vec![step.value, next_index(&counter)],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        Ok(Step::value(guarded(&source, mapped).await?))
                    })
                });
                NResult::ok(helper(rt, pull, source_close(&source)))
            }),
            method("filter", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = Rc::new(tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("filter")
                )));
                let counter = Rc::new(Cell::new(0usize));
                let (rt2, src) = (rt.clone(), source.clone());
                let pull: Pull = Rc::new(move || {
                    let (rt, source, apply, counter) =
                        (rt2.clone(), src.clone(), apply.clone(), counter.clone());
                    Box::pin(async move {
                        loop {
                            let step = source.next().await?;
                            if step.done {
                                return Ok(Step::done());
                            }
                            let kept = apply(
                                &rt,
                                vec![step.value.clone(), next_index(&counter)],
                                Value::Undefined,
                                site,
                            )
                            .await;
                            if guarded(&source, kept).await?.truthy() {
                                return Ok(step);
                            }
                        }
                    })
                });
                NResult::ok(helper(rt, pull, source_close(&source)))
            }),
            method("take", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let remaining = Rc::new(Cell::new(tri!(limit(&arg(&args, 0), "take"))));
                let src = source.clone();
                let pull: Pull = Rc::new(move || {
                    let (source, remaining) = (src.clone(), remaining.clone());
                    Box::pin(async move {
                        if remaining.get() == 0.0 {
                            source.close().await?;
                            return Ok(Step::done());
                        }
                        remaining.set(remaining.get() - 1.0);
                        source.next().await
                    })
                });
                NResult::ok(helper(rt, pull, source_close(&source)))
            }),
            method("drop", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let remaining = Rc::new(Cell::new(tri!(limit(&arg(&args, 0), "drop"))));
                let src = source.clone();
                let pull: Pull = Rc::new(move || {
                    let (source, remaining) = (src.clone(), remaining.clone());
                    Box::pin(async move {
                        while remaining.get() > 0.0 {
                            remaining.set(remaining.get() - 1.0);
                            let step = source.next().await?;
                            if step.done {
                                return Ok(Step::done());
                            }
                        }
                        source.next().await
                    })
                });
                NResult::ok(helper(rt, pull, source_close(&source)))
            }),
            method("flatMap", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = Rc::new(tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("flatMap")
                )));
                let counter = Rc::new(Cell::new(0usize));
                let inner: Rc<RefCell<Option<CursorRef>>> = Rc::new(RefCell::new(None));
                let (rt2, src, inner2) = (rt.clone(), source.clone(), inner.clone());
                let pull: Pull = Rc::new(move || {
                    let (rt, source, apply, counter, inner) = (
                        rt2.clone(),
                        src.clone(),
                        apply.clone(),
                        counter.clone(),
                        inner2.clone(),
                    );
                    Box::pin(async move {
                        loop {
                            let current = inner.borrow().clone();
                            if let Some(current) = current {
                                let step = guarded(&source, current.next().await).await?;
                                if !step.done {
                                    return Ok(step);
                                }
                                *inner.borrow_mut() = None;
                            }
                            let step = source.next().await?;
                            if step.done {
                                return Ok(Step::done());
                            }
                            let flattened = async {
                                let mapped = apply(
                                    &rt,
                                    vec![step.value, next_index(&counter)],
                                    Value::Undefined,
                                    site,
                                )
                                .await?;
                                flattenable(&rt, mapped, &method_name("flatMap"), false, site).await
                            }
                            .await;
                            let cursor = guarded(&source, flattened).await?;
                            *inner.borrow_mut() = Some(cursor);
                        }
                    })
                });
                let src = source.clone();
                let close: Close = Rc::new(move || {
                    let (source, current) = (src.clone(), inner.borrow().clone());
                    Box::pin(async move {
                        if let Some(current) = current {
                            current.close().await?;
                        }
                        source.close().await
                    })
                });
                NResult::ok(helper(rt, pull, close))
            }),
            method("reduce", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("reduce")
                ));
                let rt = rt.clone();
                NResult::future(async move {
                    let mut counter = 0usize;
                    let mut accumulator = arg(&args, 1);
                    if args.len() < 2 {
                        let first = source.next().await?;
                        if first.done {
                            return Err(type_error(
                                "Iterator.prototype.reduce of an empty iterator with no initial value.",
                            ));
                        }
                        accumulator = first.value;
                        counter = 1;
                    }
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(accumulator);
                        }
                        let index = Value::Number(counter as f64);
                        counter += 1;
                        let reduced = apply(
                            &rt,
                            vec![accumulator, step.value, index],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        accumulator = guarded(&source, reduced).await?;
                    }
                })
            }),
            method("toArray", 0, |rt, site, this, _| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let rt = rt.clone();
                NResult::future(async move {
                    let mut items = Vec::new();
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Value::Object(Obj::array(&rt.builtins.array, items)));
                        }
                        items.push(step.value);
                    }
                })
            }),
            method("forEach", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("forEach")
                ));
                let rt = rt.clone();
                NResult::future(async move {
                    let counter = Cell::new(0usize);
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Value::Undefined);
                        }
                        let called = apply(
                            &rt,
                            vec![step.value, next_index(&counter)],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        guarded(&source, called).await?;
                    }
                })
            }),
            method("some", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("some")
                ));
                let rt = rt.clone();
                NResult::future(async move {
                    let counter = Cell::new(0usize);
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Value::Bool(false));
                        }
                        let called = apply(
                            &rt,
                            vec![step.value, next_index(&counter)],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        if guarded(&source, called).await?.truthy() {
                            source.close().await?;
                            return Ok(Value::Bool(true));
                        }
                    }
                })
            }),
            method("every", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("every")
                ));
                let rt = rt.clone();
                NResult::future(async move {
                    let counter = Cell::new(0usize);
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Value::Bool(true));
                        }
                        let called = apply(
                            &rt,
                            vec![step.value, next_index(&counter)],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        if !guarded(&source, called).await?.truthy() {
                            source.close().await?;
                            return Ok(Value::Bool(false));
                        }
                    }
                })
            }),
            method("find", 1, |rt, site, this, args| {
                let source = tri!(deferred_direct(rt, this.clone(), site));
                let apply = tri!(apply_collection_callback(
                    &arg(&args, 0),
                    &method_name("find")
                ));
                let rt = rt.clone();
                NResult::future(async move {
                    let counter = Cell::new(0usize);
                    loop {
                        let step = source.next().await?;
                        if step.done {
                            return Ok(Value::Undefined);
                        }
                        let called = apply(
                            &rt,
                            vec![step.value.clone(), next_index(&counter)],
                            Value::Undefined,
                            site,
                        )
                        .await;
                        if guarded(&source, called).await?.truthy() {
                            source.close().await?;
                            return Ok(step.value);
                        }
                    }
                })
            }),
        ],
    );

    // Helpers and `Iterator.from` wrappers can be closed; collection iterators, as in JS, cannot.
    methods(
        &b.function,
        &b.iterator_helper,
        vec![method("return", 0, |rt, _, this, _| {
            let target = tri!(receiver(&this, "Iterator.prototype.return", |o| matches!(
                o.kind(),
                ObjKind::Iterator(_)
            )));
            let ObjKind::Iterator(cursor) = target.kind() else {
                unreachable!()
            };
            let (rt, cursor) = (rt.clone(), cursor.clone());
            NResult::future(async move {
                cursor.close().await?;
                Ok(iter_result(&rt, Value::Undefined, true))
            })
        })],
    );

    let iterator = constructor(
        &b.function,
        &proto,
        "Iterator",
        0,
        NativeFn {
            call: requires_new("Iterator"),
            construct: Some(Rc::new(|_, _, _, _| {
                NResult::err(type_error(
                    "Iterator is abstract; use Iterator.from(...) or a built-in iterator.",
                ))
            })),
            callback: true,
        },
    );
    let from = fn_(&b.function, "from", 1, |rt, site, _, args| {
        let value = arg(&args, 0);
        if matches!(value, Value::Object(_)) && has_prototype(&value, &rt.builtins.iterator) {
            return NResult::ok(value);
        }
        let rt = rt.clone();
        NResult::future(async move {
            let cursor = flattenable(&rt, value, "Iterator.from", true, site).await?;
            Ok(Value::Object(Obj::new(
                Some(rt.builtins.iterator_helper.clone()),
                ObjKind::Iterator(cursor),
            )))
        })
    });
    define(&iterator, "from", Value::Object(from), HIDDEN);
    Value::Object(iterator)
}

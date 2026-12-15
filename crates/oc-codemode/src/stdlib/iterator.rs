//! `Iterator`, `Iterator.prototype` helpers, and `IteratorHelper.prototype.return`. Port of `stdlib/iterator.ts`.
//!
//! Every built-in iterator and helper shares the Iterator prototype; JS gives each collection its own, which is only
//! observable through getPrototypeOf.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::future::LocalBoxFuture;

use crate::interp::coerce::coerce_to_number;
use crate::interp::errors::{JsResult, Thrown, range_error, type_error};
use crate::interp::iteration::{self, Cursor, CursorRef, Step, iterate_direct};
use crate::interp::{Rt, Site, describe_value};
use crate::object::{Obj, ObjKind};
use crate::value::Value;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return NResult::err(e),
        }
    };
}

type Pull = Rc<dyn Fn() -> LocalBoxFuture<'static, JsResult<Step>>>;
type Close = Rc<dyn Fn() -> LocalBoxFuture<'static, JsResult<()>>>;

mod globals;

pub use globals::iterator_globals;

fn method_name(name: &str) -> String {
    format!("Iterator.prototype.{name}")
}

/// A step that ran program code: when it threw, close the source first, as IteratorClose does.
async fn guarded<T>(source: &CursorRef, result: JsResult<T>) -> JsResult<T> {
    match result {
        Err(e) if !matches!(e, Thrown::Interrupt) => {
            let _ = source.close().await;
            Err(e)
        }
        other => other,
    }
}

struct HelperState {
    done: Cell<bool>,
    running: Cell<bool>,
    pull: RefCell<Option<Pull>>,
    close: RefCell<Option<Close>>,
}

impl HelperState {
    fn enter(&self) -> JsResult<()> {
        if self.running.get() {
            return Err(type_error("Iterator helper is already running."));
        }
        self.running.set(true);
        Ok(())
    }
}

/// A lazy helper: `pull` advances it once. Once it reports done, throws, or is closed, it stays done. A callback that
/// re-enters its own helper is a TypeError, as for a running generator.
struct HelperCursor(Rc<HelperState>);

impl Cursor for HelperCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        let state = self.0.clone();
        Box::pin(async move {
            if state.done.get() {
                return Ok(Step::done());
            }
            state.enter()?;
            let pull = state.pull.borrow().clone();
            let result = match pull {
                Some(pull) => pull().await,
                None => Ok(Step::done()),
            };
            state.running.set(false);
            state.done.set(match &result {
                Ok(step) => step.done,
                Err(_) => true,
            });
            result
        })
    }
    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        let state = self.0.clone();
        Box::pin(async move {
            if state.done.get() {
                return Ok(());
            }
            state.enter()?;
            state.done.set(true);
            let close = state.close.borrow().clone();
            let result = match close {
                Some(close) => close().await,
                None => Ok(()),
            };
            state.running.set(false);
            result
        })
    }
    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new((
            self.0.pull.borrow_mut().take(),
            self.0.close.borrow_mut().take(),
        ))
    }
}

fn source_close(source: &CursorRef) -> Close {
    let source = source.clone();
    Rc::new(move || source.close())
}

fn helper(rt: &Rt, pull: Pull, close: Close) -> Value {
    let cursor: CursorRef = Rc::new(HelperCursor(Rc::new(HelperState {
        done: Cell::new(false),
        running: Cell::new(false),
        pull: RefCell::new(Some(pull)),
        close: RefCell::new(Some(close)),
    })));
    Value::Object(Obj::new(
        Some(rt.builtins.iterator_helper.clone()),
        ObjKind::Iterator(cursor),
    ))
}

/// GetIteratorDirect is deferred until the helper is pulled. This matches the v2.4.2 host, which permits creating
/// helpers from objects with an invalid `next` property and throws only when the helper is consumed.
struct DeferredDirectCursor {
    rt: Rt,
    value: Value,
    site: Site,
    cursor: Rc<RefCell<Option<CursorRef>>>,
}

impl Cursor for DeferredDirectCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        let (rt, value, site, cell) = (
            self.rt.clone(),
            self.value.clone(),
            self.site,
            self.cursor.clone(),
        );
        Box::pin(async move {
            let existing = { cell.borrow().clone() };
            let cursor = match existing {
                Some(cursor) => cursor,
                None => {
                    let cursor = iterate_direct(&rt, &value, None, site)?;
                    *cell.borrow_mut() = Some(cursor.clone());
                    cursor
                }
            };
            cursor.next().await
        })
    }

    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        let (rt, value, site, cell) = (
            self.rt.clone(),
            self.value.clone(),
            self.site,
            self.cursor.clone(),
        );
        Box::pin(async move {
            let cursor = match { cell.borrow().clone() } {
                Some(cursor) => Some(cursor),
                None => match iterate_direct(&rt, &value, None, site) {
                    Ok(cursor) => {
                        *cell.borrow_mut() = Some(cursor.clone());
                        Some(cursor)
                    }
                    // Iterator helper close must remain safe when creation was allowed to defer an invalid `next`.
                    Err(_) => None,
                },
            };
            if let Some(cursor) = cursor {
                cursor.close().await
            } else {
                Ok(())
            }
        })
    }

    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new((self.value.clone(), self.cursor.borrow_mut().take()))
    }
}

fn deferred_direct(rt: &Rt, value: Value, site: Site) -> JsResult<CursorRef> {
    if rt.compatibility != crate::codemode::CompatibilityProfile::OpenCodeV242
        || !matches!(value, Value::Object(_))
    {
        return iterate_direct(rt, &value, None, site);
    }
    Ok(Rc::new(DeferredDirectCursor {
        rt: rt.clone(),
        value,
        site,
        cursor: Rc::new(RefCell::new(None)),
    }))
}

/// GetIteratorFlattenable: an iterable by `[Symbol.iterator]`, otherwise the object itself as an iterator.
async fn flattenable(
    rt: &Rt,
    value: Value,
    name: &str,
    strings: bool,
    site: Site,
) -> JsResult<CursorRef> {
    let rejected = match &value {
        Value::String(_) => !strings,
        Value::Object(_) => false,
        _ => true,
    };
    if rejected {
        return Err(type_error(format!(
            "{name} expects an iterable or iterator, received {}.",
            describe_value(&value)
        )));
    }
    if let Some(cursor) = iteration::iterate(rt, &value, None, site).await? {
        return Ok(cursor);
    }
    deferred_direct(rt, value, site)
}

fn limit(value: &Value, name: &str) -> JsResult<f64> {
    if matches!(value, Value::BigInt(_)) {
        return Err(type_error("Cannot convert a BigInt value to a number."));
    }
    let count = coerce_to_number(value).trunc();
    if count.is_nan() || count < 0.0 {
        return Err(range_error(format!(
            "{} expects a non-negative count, received {}.",
            method_name(name),
            crate::number::to_string(count)
        )));
    }
    Ok(count)
}

fn next_index(counter: &Cell<usize>) -> Value {
    let index = counter.get();
    counter.set(index + 1);
    Value::Number(index as f64)
}

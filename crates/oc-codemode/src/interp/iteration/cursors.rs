//! Built-in collection cursors (split from `iteration` for size): map,
//! list, and function cursors plus the builtin-cursor dispatch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::super::Rt;
use super::super::errors::JsResult;
use crate::object::{Obj, ObjKind, get};
use crate::value::{JsStr, PropKey, Value};

use super::{ArrayCursor, Cursor, Mode, Step, ready};

/// A live Map/Set iterator over insertion order (tombstones keep the position stable).
pub struct MapCursor {
    target: RefCell<Option<Obj>>,
    index: Cell<usize>,
    mode: Mode,
    array_proto: Obj,
}

impl MapCursor {
    pub fn cursor(rt: &Rt, target: Obj, mode: Mode) -> Rc<dyn Cursor> {
        Rc::new(MapCursor {
            target: RefCell::new(Some(target)),
            index: Cell::new(0),
            mode,
            array_proto: rt.builtins.array.clone(),
        })
    }
}

impl Cursor for MapCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        let Some(target) = self.target.borrow().clone() else {
            return ready(Ok(Step::done()));
        };
        let (data, is_set) = match target.kind() {
            ObjKind::Map(m) => (m, false),
            ObjKind::Set(s) => (s, true),
            _ => return ready(Ok(Step::done())),
        };
        let found = {
            let d = data.borrow();
            let mut i = self.index.get();
            let mut found = None;
            while i < d.entries.len() {
                if let Some((k, v)) = &d.entries[i] {
                    found = Some((i, k.clone(), v.clone()));
                    break;
                }
                i += 1;
            }
            found
        };
        match found {
            None => {
                *self.target.borrow_mut() = None;
                ready(Ok(Step::done()))
            }
            Some((i, k, v)) => {
                self.index.set(i + 1);
                let value = match (self.mode, is_set) {
                    (Mode::Keys, _) | (Mode::Values, true) => k,
                    (Mode::Values, false) => v,
                    (Mode::Entries, true) => {
                        Value::Object(Obj::array(&self.array_proto, vec![k.clone(), k]))
                    }
                    (Mode::Entries, false) => {
                        Value::Object(Obj::array(&self.array_proto, vec![k, v]))
                    }
                };
                ready(Ok(Step::value(value)))
            }
        }
    }
    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        ready(Ok(()))
    }
    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new(self.target.borrow_mut().take())
    }
}

/// A cursor over a fixed list (string code points, `arguments`, snapshots).
pub struct ListCursor {
    items: RefCell<std::collections::VecDeque<Value>>,
}

impl ListCursor {
    pub fn cursor(items: Vec<Value>) -> Rc<dyn Cursor> {
        Rc::new(ListCursor {
            items: RefCell::new(items.into()),
        })
    }
}

impl Cursor for ListCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        let item = self.items.borrow_mut().pop_front();
        ready(Ok(match item {
            Some(v) => Step::value(v),
            None => Step::done(),
        }))
    }
    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        ready(Ok(()))
    }
    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new(std::mem::take(&mut *self.items.borrow_mut()))
    }
}

/// A cursor whose steps are produced by closures (helpers, generated sequences).
pub type StepFn = dyn Fn() -> LocalBoxFuture<'static, JsResult<Step>>;
/// Close hook of an [`FnCursor`].
pub type CloseFn = dyn Fn() -> LocalBoxFuture<'static, JsResult<()>>;

pub struct FnCursor {
    pub next: RefCell<Option<Rc<StepFn>>>,
    pub close: RefCell<Option<Rc<CloseFn>>>,
}

impl FnCursor {
    pub fn cursor(
        next: impl Fn() -> LocalBoxFuture<'static, JsResult<Step>> + 'static,
        close: impl Fn() -> LocalBoxFuture<'static, JsResult<()>> + 'static,
    ) -> Rc<dyn Cursor> {
        Rc::new(FnCursor {
            next: RefCell::new(Some(Rc::new(next))),
            close: RefCell::new(Some(Rc::new(close))),
        })
    }
}

impl Cursor for FnCursor {
    fn next(&self) -> LocalBoxFuture<'static, JsResult<Step>> {
        match self.next.borrow().clone() {
            Some(f) => f(),
            None => ready(Ok(Step::done())),
        }
    }
    fn close(&self) -> LocalBoxFuture<'static, JsResult<()>> {
        match self.close.borrow().clone() {
            Some(f) => f(),
            None => ready(Ok(())),
        }
    }
    fn teardown(&self) -> Box<dyn std::any::Any> {
        Box::new((
            self.next.borrow_mut().take(),
            self.close.borrow_mut().take(),
        ))
    }
}

/// Code points of a string, as `for...of` yields them.
pub fn string_code_points(s: &JsStr) -> Vec<Value> {
    let u = s.units();
    let mut out = Vec::new();
    let mut i = 0;
    while i < u.len() {
        let c = u[i];
        if (0xD800..0xDC00).contains(&c) && i + 1 < u.len() && (0xDC00..0xE000).contains(&u[i + 1])
        {
            out.push(Value::String(JsStr::from_slice(&u[i..i + 2])));
            i += 2;
        } else {
            out.push(Value::String(JsStr::from_slice(&u[i..i + 1])));
            i += 1;
        }
    }
    out
}

/// The built-in iteration `for...of` and spread use, when this kind of value has one.
pub fn builtin_cursor(rt: &Rt, value: &Value) -> Option<Rc<dyn Cursor>> {
    match value {
        Value::String(s) => Some(ListCursor::cursor(string_code_points(s))),
        Value::Object(o) => match o.kind() {
            ObjKind::Iterator(c) => Some(c.clone()),
            ObjKind::Array(_) | ObjKind::Bytes(_) => {
                Some(ArrayCursor::cursor(rt, o.clone(), Mode::Values))
            }
            ObjKind::Arguments => {
                let keys = crate::object::keys(o);
                let values = keys
                    .into_iter()
                    .map(|k| get(o, &PropKey::Str(k)).unwrap_or_default())
                    .collect();
                Some(ListCursor::cursor(values))
            }
            ObjKind::Map(_) => Some(MapCursor::cursor(rt, o.clone(), Mode::Entries)),
            ObjKind::Set(_) => Some(MapCursor::cursor(rt, o.clone(), Mode::Values)),
            ObjKind::URLSearchParams(p) => Some(crate::stdlib::url::params_cursor(
                rt,
                p.clone(),
                Mode::Entries,
            )),
            ObjKind::Headers(_) => Some(crate::stdlib::headers::headers_cursor(
                rt,
                o.clone(),
                Mode::Entries,
            )),
            _ => None,
        },
        _ => None,
    }
}

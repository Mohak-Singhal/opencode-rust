//! The shared callback methods (`map`, `filter`, `find*`, `some`, `every`, `forEach`, `reduce*`) over an
//! [`Elements`] accessor set; see the parent module docs.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use crate::interp::callback::{Callback, apply_collection_callback};
use crate::interp::errors::{JsResult, type_error};
use crate::interp::function::{Method, NResult, arg, method};
use crate::interp::{Rt, Site};
use crate::object::Obj;
use crate::value::Value;

/// How [`callback_methods`] reads its receiver; see the module docs.
pub type ReceiverFn = dyn Fn(&Value, &str) -> JsResult<Obj>;
/// Length accessor of [`Elements`].
pub type LengthFn = dyn Fn(&Obj) -> usize;
/// Index accessor of [`Elements`].
pub type GetFn = dyn Fn(&Obj, usize) -> Option<Value>;
/// Wrap-to-result accessor of [`Elements`].
pub type WrapFn = dyn Fn(&Rt, &Obj, Vec<Option<Value>>) -> JsResult<Value>;

#[derive(Clone)]
pub struct Elements {
    pub receiver: Rc<ReceiverFn>,
    pub length: Rc<LengthFn>,
    pub get: Rc<GetFn>,
    pub wrap: Rc<WrapFn>,
}

/// One callback-method call: the receiver, its accessors, and the admitted callback.
struct Walk {
    rt: Rt,
    site: Site,
    elements: Elements,
    target: Obj,
    call: Callback,
    this_arg: Value,
    args: Vec<Value>,
    label: &'static str,
}

impl Walk {
    fn len(&self) -> usize {
        (self.elements.length)(&self.target)
    }
    fn at(&self, index: usize) -> Option<Value> {
        (self.elements.get)(&self.target, index)
    }
    async fn apply(&self, args: Vec<Value>) -> JsResult<Value> {
        (self.call)(&self.rt, args, self.this_arg.clone(), self.site).await
    }
    /// `[element, index, receiver]`.
    async fn visit(&self, item: Value, index: usize) -> JsResult<Value> {
        self.apply(vec![
            item,
            Value::Number(index as f64),
            Value::Object(self.target.clone()),
        ])
        .await
    }
}

type Body = fn(Walk) -> LocalBoxFuture<'static, JsResult<Value>>;

async fn walk_map(w: Walk) -> JsResult<Value> {
    let length = w.len();
    let mut values: Vec<Option<Value>> = vec![None; length];
    for (index, slot) in values.iter_mut().enumerate() {
        let Some(item) = w.at(index) else { continue };
        *slot = Some(w.visit(item, index).await?);
    }
    (w.elements.wrap)(&w.rt, &w.target, values)
}

async fn walk_filter(w: Walk) -> JsResult<Value> {
    let length = w.len();
    let mut values = Vec::new();
    for index in 0..length {
        let Some(item) = w.at(index) else { continue };
        if w.visit(item.clone(), index).await?.truthy() {
            values.push(Some(item));
        }
    }
    (w.elements.wrap)(&w.rt, &w.target, values)
}

async fn walk_find(w: Walk) -> JsResult<Value> {
    let length = w.len();
    for index in 0..length {
        let item = w.at(index).unwrap_or_default();
        if w.visit(item.clone(), index).await?.truthy() {
            return Ok(item);
        }
    }
    Ok(Value::Undefined)
}

async fn walk_find_index(w: Walk) -> JsResult<Value> {
    let length = w.len();
    for index in 0..length {
        if w.visit(w.at(index).unwrap_or_default(), index)
            .await?
            .truthy()
        {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

async fn walk_find_last(w: Walk) -> JsResult<Value> {
    for index in (0..w.len()).rev() {
        let item = w.at(index).unwrap_or_default();
        if w.visit(item.clone(), index).await?.truthy() {
            return Ok(item);
        }
    }
    Ok(Value::Undefined)
}

async fn walk_find_last_index(w: Walk) -> JsResult<Value> {
    for index in (0..w.len()).rev() {
        if w.visit(w.at(index).unwrap_or_default(), index)
            .await?
            .truthy()
        {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

async fn walk_some(w: Walk) -> JsResult<Value> {
    let length = w.len();
    for index in 0..length {
        let Some(item) = w.at(index) else { continue };
        if w.visit(item, index).await?.truthy() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

async fn walk_every(w: Walk) -> JsResult<Value> {
    let length = w.len();
    for index in 0..length {
        let Some(item) = w.at(index) else { continue };
        if !w.visit(item, index).await?.truthy() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

async fn walk_for_each(w: Walk) -> JsResult<Value> {
    let length = w.len();
    for index in 0..length {
        if let Some(item) = w.at(index) {
            w.visit(item, index).await?;
        }
    }
    Ok(Value::Undefined)
}

async fn walk_reduce(w: Walk) -> JsResult<Value> {
    let length = w.len();
    let mut start = 0;
    let mut accumulator = arg(&w.args, 1);
    if w.args.len() < 2 {
        while start < length && w.at(start).is_none() {
            start += 1;
        }
        if start == length {
            return Err(type_error(format!(
                "{}.reduce of an empty array with no initial value.",
                w.label
            )));
        }
        accumulator = w.at(start).unwrap_or_default();
        start += 1;
    }
    for index in start..length {
        let Some(item) = w.at(index) else { continue };
        accumulator = w
            .apply(vec![
                accumulator,
                item,
                Value::Number(index as f64),
                Value::Object(w.target.clone()),
            ])
            .await?;
    }
    Ok(accumulator)
}

async fn walk_reduce_right(w: Walk) -> JsResult<Value> {
    let mut start = w.len() as isize - 1;
    let mut accumulator = arg(&w.args, 1);
    if w.args.len() < 2 {
        while start >= 0 && w.at(start as usize).is_none() {
            start -= 1;
        }
        if start < 0 {
            return Err(type_error(format!(
                "{}.reduceRight of an empty array with no initial value.",
                w.label
            )));
        }
        accumulator = w.at(start as usize).unwrap_or_default();
        start -= 1;
    }
    let mut index = start;
    while index >= 0 {
        if let Some(item) = w.at(index as usize) {
            accumulator = w
                .apply(vec![
                    accumulator,
                    item,
                    Value::Number(index as f64),
                    Value::Object(w.target.clone()),
                ])
                .await?;
        }
        index -= 1;
    }
    Ok(accumulator)
}

/// The callback methods Array and Uint8Array share; see the module docs.
pub fn callback_methods(label: &'static str, elements: Elements) -> Vec<Method> {
    let iterate = |name: &'static str, body: Body| -> Method {
        let elements = elements.clone();
        method(name, 1, move |rt, site, this, args| {
            let target = tri!((elements.receiver)(&this, name));
            let call = tri!(apply_collection_callback(
                &arg(&args, 0),
                &format!("{label}.{name}")
            ));
            // reduce and reduceRight take an initial value where the others take a thisArg.
            let this_arg = if name.starts_with("reduce") {
                Value::Undefined
            } else {
                arg(&args, 1)
            };
            NResult::Future(body(Walk {
                rt: rt.clone(),
                site,
                elements: elements.clone(),
                target,
                call,
                this_arg,
                args,
                label,
            }))
        })
    };
    vec![
        iterate("map", |w| Box::pin(walk_map(w))),
        iterate("filter", |w| Box::pin(walk_filter(w))),
        iterate("find", |w| Box::pin(walk_find(w))),
        iterate("findIndex", |w| Box::pin(walk_find_index(w))),
        iterate("findLast", |w| Box::pin(walk_find_last(w))),
        iterate("findLastIndex", |w| Box::pin(walk_find_last_index(w))),
        iterate("some", |w| Box::pin(walk_some(w))),
        iterate("every", |w| Box::pin(walk_every(w))),
        iterate("forEach", |w| Box::pin(walk_for_each(w))),
        iterate("reduce", |w| Box::pin(walk_reduce(w))),
        iterate("reduceRight", |w| Box::pin(walk_reduce_right(w))),
    ]
}

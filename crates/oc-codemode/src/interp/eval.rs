//! The AST evaluator. Port of `interpreter/interpreter.ts`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::coerce::{Hint, coerce_to_number, coerce_to_string, to_primitive};
use super::errors::*;
use super::function::{Closure, FuncImpl, NResult, make_function};
use super::generators::{GeneratorHandle, ReqKind, suspend_body};
use super::iteration::{self, builtin_cursor};
use super::limits::{MAX_CALL_DEPTH, check_string_length};
use super::references::reject_circular_insertion;
use super::{Binding, Env, Rt, Site, new_env};
use crate::ast::*;
use crate::object::{
    self, FROZEN, HIDDEN, Obj, ObjKind, define, get_with_receiver, has, has_prototype, record,
    remove, set,
};
use crate::value::{JsStr, PropKey, Sym, ToolRef, Value};

mod analysis;
mod calls;
mod expressions;
mod functions;
mod members;
mod operators;
mod patterns;
mod scopes;
mod statements;
mod yielding;

pub use analysis::collect_pattern_names;
use analysis::{collect_var_names, pattern_names, uses_arguments};
use operators::is_primitive_operator;
pub use operators::{apply_binary_operator, js_mod, js_pow};

/// A statement's completion.
#[derive(Clone)]
pub enum Completion {
    Normal,
    Return(Value),
    Break(Option<Rc<str>>),
    Continue(Option<Rc<str>>),
}

type Labels = Option<Rc<Vec<Rc<str>>>>;

fn has_label(labels: &Labels, label: &Rc<str>) -> bool {
    labels
        .as_ref()
        .map(|l| l.iter().any(|x| x == label))
        .unwrap_or(false)
}

/// What a loop does with its body's result: exit with a completion, or None to keep iterating.
fn loop_exit(result: Completion, labels: &Labels) -> Option<Completion> {
    match result {
        Completion::Return(_) => Some(result),
        Completion::Break(Some(ref l)) if !has_label(labels, l) => Some(result),
        Completion::Break(_) => Some(Completion::Normal),
        Completion::Continue(Some(ref l)) if !has_label(labels, l) => Some(result),
        _ => None,
    }
}

/// A property key as evaluated: numbers stay numbers so tool paths can reject them.
#[derive(Clone)]
enum EvKey {
    Str(JsStr),
    Num(f64),
    Sym(Sym),
}

impl EvKey {
    fn prop(&self) -> PropKey {
        match self {
            EvKey::Str(s) => PropKey::Str(s.clone()),
            EvKey::Num(n) => PropKey::Str(JsStr::from(crate::number::to_string(*n))),
            EvKey::Sym(s) => PropKey::Sym(*s),
        }
    }
}

/// ToPropertyKey on a primitive (or an opaque value, which keeps its built-in string form).
fn primitive_key(value: &Value) -> EvKey {
    match value {
        Value::String(s) => EvKey::Str(s.clone()),
        Value::Number(n) => EvKey::Num(*n),
        Value::Symbol(s) => EvKey::Sym(*s),
        other => EvKey::Str(coerce_to_string(other)),
    }
}

#[derive(Clone, Copy)]
enum BindMode {
    Declare { mutable: bool, initialize: bool },
    Assign,
}

/// A resolved member: the object to read through and the receiver inherited accessors see.
enum MemberRef {
    Prop {
        target: Obj,
        key: PropKey,
        receiver: Value,
    },
    Tool(ToolRef),
    Value(Value),
}

/// Native engines name the callee (`search(...).catch is not a function`), including call chains.
fn callee_description(node: Option<&Expr>) -> Option<String> {
    match node? {
        Expr::Ident(i) => Some(i.name.to_string()),
        Expr::Call { callee, .. } => callee_description(Some(callee)).map(|t| format!("{t}(...)")),
        Expr::Member(m) => {
            let key = match &m.property {
                MemberProp::Ident(i) => i.name.to_string(),
                MemberProp::Computed(e) => match &**e {
                    Expr::Lit(Lit {
                        value: LitValue::String(s),
                        ..
                    }) => String::from_utf16_lossy(s),
                    _ => return None,
                },
                MemberProp::Private(_) => return None,
            };
            let object = callee_description(Some(&m.object))?;
            Some(format!("{object}.{key}"))
        }
        _ => None,
    }
}

/// A string literal's value as a Rust string (module specifiers).
fn lit_string(node: &Lit) -> String {
    match &node.value {
        LitValue::String(units) => String::from_utf16_lossy(units),
        _ => String::new(),
    }
}

fn literal(node: &Lit) -> JsResult<Value> {
    Ok(match &node.value {
        LitValue::Null => Value::Null,
        LitValue::Bool(b) => Value::Bool(*b),
        LitValue::Number(n) => Value::Number(*n),
        LitValue::String(s) => Value::String(JsStr::from_rc(s.clone())),
        LitValue::BigInt(n) => crate::stdlib::bigint::literal(n)?,
        LitValue::Regex { .. } => return Err(unsupported_syntax("RegExpLiteral", node.loc)),
    })
}

fn literal_key(node: &Lit) -> JsResult<EvKey> {
    Ok(primitive_key(&literal(node)?))
}

fn field_assignment(key: Expr, value: Option<Expr>, loc: Loc) -> Stmt {
    let member = Member {
        object: Box::new(Expr::This(loc)),
        property: MemberProp::Computed(Box::new(key)),
        optional: false,
        loc,
    };
    let value = value.unwrap_or_else(|| Expr::Unary {
        op: UnaryOp::Void,
        argument: Box::new(Expr::Lit(Lit {
            value: LitValue::Number(0.0),
            loc,
        })),
        loc,
    });
    Stmt::Expr {
        expr: Expr::Assign {
            op: AssignOp::Assign,
            left: Box::new(Pat::Member(member)),
            right: Box::new(value),
            loc,
        },
        directive: None,
        loc,
    }
}

fn class_key_expr(key: PropKey, loc: Loc) -> JsResult<Expr> {
    let PropKey::Str(key) = key else {
        return Err(unsupported_syntax("PrivateIdentifier", loc));
    };
    Ok(Expr::Lit(Lit {
        value: LitValue::String(Rc::from(key.units())),
        loc,
    }))
}

fn instanceof_value(lhs: &Value, rhs: &Value, node: Loc) -> JsResult<bool> {
    let Value::Object(r) = rhs else {
        return Err(type_error_at(
            "The right-hand side of 'instanceof' is not callable.",
            node,
        ));
    };
    if !r.is_callable() {
        return Err(type_error_at(
            "The right-hand side of 'instanceof' is not callable.",
            node,
        ));
    }
    let prototype =
        object::get(r, &PropKey::str("prototype")).map_err(|e| locate(e, Some(node)))?;
    let Value::Object(p) = prototype else {
        return Err(type_error_at(
            "The right-hand side of 'instanceof' has no 'prototype' object.",
            node,
        ));
    };
    Ok(has_prototype(lhs, &p))
}

/// One activation: the top-level program or a single function call.
pub struct Frame {
    pub rt: Rt,
    /// Nested call depth; resets when an await resumes, since the continuation runs from the job queue.
    pub depth: Cell<usize>,
    /// The call site this frame runs under (Effect's `CallSite` context).
    pub ambient: Site,
    /// Immutable activation snapshot used to materialize Error.stack.
    pub error_stack_id: Cell<usize>,
    /// The generator whose body this frame runs, where `yield` suspends.
    pub generator: RefCell<Option<Rc<GeneratorHandle>>>,
    pub gen_async: Cell<bool>,
    /// Whether this frame runs the program itself (set by `run`), not a function it calls.
    pub program: Cell<bool>,
}

/// The single dispatch for calls made by built-ins (upstream `ctx.call`): a root frame at depth 0.
pub async fn call_value(
    rt: &Rt,
    callable: &Value,
    this: Value,
    args: Vec<Value>,
    site: Site,
) -> JsResult<Value> {
    let frame = Frame::new(rt.clone(), 0, site);
    frame.call(callable.clone(), this, args, None, None).await
}

/// The asynchronous counterpart of `Object.entries` used by host built-ins which consume a record. Ordinary
/// getter accessors are JavaScript calls and must run through the same evaluator as a property read.
pub async fn enumerable_string_entries(
    rt: &Rt,
    target: &Obj,
    site: Site,
) -> JsResult<Vec<(JsStr, Value)>> {
    let mut out = Vec::new();
    for key in object::enumerable_keys(target) {
        let PropKey::Str(name) = key.clone() else {
            continue;
        };
        let value = match object::own(target, &key) {
            Some(object::Slot::JsAccessor { get, .. }) => match get {
                Some(getter) => {
                    call_value(rt, &getter, Value::Object(target.clone()), Vec::new(), site).await?
                }
                None => Value::Undefined,
            },
            Some(_) => object::get_own(target, &key)?,
            None => continue,
        };
        out.push((name, value));
    }
    Ok(out)
}

/// Await: suspends the innermost async body until `value` settles; a stall while it waits is reported at `node`.
pub async fn await_value(rt: &Rt, value: Value, node: Option<Loc>) -> JsResult<Value> {
    super::runner::await_value(rt, value, node)
        .await
        .map_err(|error| super::errors::locate_await(error, node))
}

/// A native promise, or an object with a callable `then`.
fn is_thenable(value: &Value) -> bool {
    match value {
        Value::Object(o) => {
            o.is_promise()
                || object::get(o, &PropKey::str("then"))
                    .map(|t| t.js_typeof() == "function")
                    .unwrap_or(false)
        }
        _ => false,
    }
}

impl Frame {
    pub fn new(rt: Rt, depth: usize, ambient: Site) -> Frame {
        Frame {
            rt,
            depth: Cell::new(depth),
            ambient,
            error_stack_id: Cell::new(ambient.stack_id),
            generator: RefCell::new(None),
            gen_async: Cell::new(false),
            program: Cell::new(false),
        }
    }

    fn site(&self, node: Option<Loc>) -> Site {
        Site {
            node,
            depth: self.depth.get(),
            stack_id: self.error_stack_id.get(),
        }
    }

    // ---- awaiting ----

    /// The continuation runs from the job queue, so the stack below it is gone when it resumes.
    pub async fn await_value(&self, value: Value, node: Option<Loc>) -> JsResult<Value> {
        let result = await_value(&self.rt, value, node).await;
        self.depth.set(0);
        result
    }
}

fn located(e: Thrown, node: Option<Loc>) -> Thrown {
    locate(e, node)
}

/// The program value a handler receives for a failure; one failure always yields the same value.
pub fn materialize(rt: &Rt, thrown: &Thrown) -> Value {
    materialize_at(rt, thrown, 0)
}

pub fn materialize_at(rt: &Rt, thrown: &Thrown, stack_id: usize) -> Value {
    match thrown {
        Thrown::Value(v) => v.clone(),
        Thrown::Pending(p) => {
            if let Some(v) = p.value.borrow().clone() {
                return Value::Object(v);
            }
            let value = super::globals::create_error_value(
                rt.builtins.error(p.error_type),
                Some(&p.message),
            );
            super::globals::attach_stack(rt, &value, *p.node.borrow(), stack_id);
            if let ObjKind::Error(host) = value.kind() {
                *host.borrow_mut() = Some(p.clone());
            }
            *p.value.borrow_mut() = Some(value.clone());
            Value::Object(value)
        }
        Thrown::ToolFailureAt { message, node } => {
            let value = super::globals::create_error_value(
                rt.builtins.error(ErrorType::Error),
                Some(message),
            );
            super::globals::attach_stack(rt, &value, *node, stack_id);
            Value::Object(value)
        }
        other => {
            let message = super::globals::normalize_error(other).message;
            Value::Object(super::globals::create_error_value(
                rt.builtins.error(ErrorType::Error),
                Some(&message),
            ))
        }
    }
}

/// `record` helper re-exported for natives.
pub fn plain_record(rt: &Rt, fields: Vec<(&str, Value)>) -> Value {
    Value::Object(record(&rt.builtins.object, fields))
}

/// Upstream `NResult` adapter: run a native in a fresh frame.
pub fn native_future(f: impl std::future::Future<Output = JsResult<Value>> + 'static) -> NResult {
    NResult::future(f)
}

#[allow(dead_code)]
fn _assert_hashmap(_: HashMap<u8, u8>) {}

/// A call of the tool at `path` (see `Evaluator::create_tool_call_promise`).
pub(crate) fn tool_call(
    rt: &Rt,
    path: Vec<Rc<str>>,
    args: Vec<Value>,
    node: Option<Loc>,
) -> JsResult<Obj> {
    let label = path.iter().fold(String::from("tools"), |at, key| {
        crate::tool_runtime::member(&at, key)
    });
    let promise = rt.runner.new_promise(rt)?;
    let made = rt.runner.resolving(&promise, node);
    match super::extensions::cross_arguments(&args, &label, false) {
        Err(error) => made.reject(rt, error),
        Ok(super::extensions::Crossed::Ready(host_args)) => {
            let path: Vec<String> = path.iter().map(|s| s.to_string()).collect();
            crate::tool_runtime::start_tool(
                rt,
                crate::tool_runtime::ToolTarget::Path(path),
                host_args,
                made,
                node,
            );
        }
        Ok(super::extensions::Crossed::Waiting(waiting)) => {
            let task_rt = rt.clone();
            let task = async move {
                let rt = task_rt;
                for p in waiting {
                    if let Err(e) = super::runner::await_value(&rt, Value::Object(p), None).await {
                        return made.reject(&rt, e);
                    }
                }
                match tool_call(&rt, path, args, node) {
                    Ok(again) => made.resolve(&rt, Value::Object(again)),
                    Err(e) => made.reject(&rt, e),
                }
            };
            rt.runner.spawn_async(Box::pin(task), &promise);
        }
    }
    Ok(promise)
}

//! Call/member/object/array/template expression evaluation (`Frame` methods
//! extracted from `expressions.rs`; behavior-neutral relocation).

use super::super::{EvKey, Frame, MemberRef, literal_key};
use crate::ast::{Expr, ExprOrSpread, Loc, Member, ObjectMember, PropKind, Template};
use crate::interp::coerce::{Hint, coerce_to_string};
use crate::interp::errors::{JsResult, Thrown, type_error_at};
use crate::interp::limits::check_string_length;
use crate::interp::{Env, iteration};
use crate::object;
use crate::object::{FROZEN, Obj, define};
use crate::value::{JsStr, Sym, Value};

impl Frame {
    pub(super) async fn call_expr(
        &self,
        env: &Env,
        callee: &Expr,
        arguments: &[ExprOrSpread],
        optional: bool,
        node: Loc,
    ) -> JsResult<Value> {
        if let Expr::Super(loc) = callee {
            let Value::Object(super_constructor) =
                self.lookup(env, "[[superConstructor]]", *loc)?
            else {
                return Err(type_error_at("Super constructor is not available.", *loc));
            };
            let this = self.lookup(env, "this", *loc)?;
            let args = self.call_arguments(env, arguments).await?;
            let result = if matches!(
                object::get_str(&super_constructor, "[[classConstructor]]"),
                Ok(Value::Bool(true))
            ) {
                self.construct_class(&super_constructor, this, args, node, callee)
                    .await?
            } else if let Some(construct) = super_constructor
                .native_fn()
                .and_then(|native| native.construct.clone())
            {
                let Value::Object(new_target) = self.lookup(env, "[[newTarget]]", *loc)? else {
                    return Err(type_error_at("Super constructor is not available.", *loc));
                };
                construct(&self.rt, self.site(Some(node)), args, new_target.clone())
                    .resolve()
                    .await?
            } else {
                return self
                    .call(
                        Value::Object(super_constructor),
                        this,
                        args,
                        Some(node),
                        Some(callee),
                    )
                    .await;
            };
            if let Some(scope) = env.lookup("this")
                && let Some(binding) = scope.vars.borrow_mut().get_mut("this")
            {
                binding.value = result.clone();
            }
            if let Value::Object(new_target) = self.lookup(env, "[[newTarget]]", *loc)? {
                self.initialize_class_fields(&new_target, result.clone(), node)
                    .await?;
            }
            return Ok(result);
        }
        let (callable, this) = match callee {
            Expr::Member(m) => self.read_method(env, m).await?,
            other => (self.eval(env, other).await?, Value::Undefined),
        };
        if callable.is_nullish() && optional {
            return Err(Thrown::ShortCircuit);
        }
        let args = self.call_arguments(env, arguments).await?;
        self.call(callable, this, args, Some(node), Some(callee))
            .await
    }

    pub(super) async fn read_method(&self, env: &Env, node: &Member) -> JsResult<(Value, Value)> {
        Ok(match self.member_reference(env, node).await? {
            MemberRef::Tool(t) => (Value::Tool(t), Value::Undefined),
            MemberRef::Value(v) => (v, Value::Undefined),
            MemberRef::Prop {
                target,
                key,
                receiver,
            } => (
                self.read_reference(&target, &key, node, &receiver).await?,
                receiver,
            ),
        })
    }

    pub(super) async fn object_expr(
        &self,
        env: &Env,
        properties: &[ObjectMember],
    ) -> JsResult<Value> {
        let object = Obj::ordinary(&self.rt.builtins.object);
        for property in properties {
            match property {
                ObjectMember::Spread { argument, loc } => {
                    let spread = self.eval(env, argument).await?;
                    if spread.is_nullish() {
                        continue;
                    }
                    let source = crate::stdlib::object::enumerable_source(
                        &self.rt,
                        "Object spread",
                        &spread,
                        Some(*loc),
                    )?;
                    object::assign(&object, &source, None)?;
                }
                ObjectMember::Prop(p) => {
                    let key = match &p.key {
                        crate::ast::PropKey::Computed(e) => {
                            let v = self.eval(env, e).await?;
                            self.to_property_key(v, e.loc()).await?
                        }
                        crate::ast::PropKey::Ident(i) => EvKey::Str(JsStr::from(&*i.name)),
                        crate::ast::PropKey::Lit(l) => literal_key(l)?,
                        crate::ast::PropKey::Private(i) => {
                            return Err(type_error_at(
                                "Unsupported object property key shape.",
                                i.loc,
                            ));
                        }
                    };
                    let name = match &key {
                        EvKey::Sym(Sym::Iterator) => "[Symbol.iterator]".to_string(),
                        EvKey::Sym(Sym::AsyncIterator) => "[Symbol.asyncIterator]".to_string(),
                        EvKey::Sym(Sym::ToPrimitive) => "[Symbol.toPrimitive]".to_string(),
                        EvKey::Sym(Sym::ToStringTag) => "[Symbol.toStringTag]".to_string(),
                        other => other.prop().display(),
                    };
                    let value = self.eval_named(env, &p.value, &name).await?;
                    match p.kind {
                        PropKind::Init => define(&object, key.prop(), value, object::DATA),
                        PropKind::Get => object::define_js_accessor_enumerable(
                            &object,
                            key.prop(),
                            Some(value),
                            None,
                        ),
                        PropKind::Set => object::define_js_accessor_enumerable(
                            &object,
                            key.prop(),
                            None,
                            Some(value),
                        ),
                    }
                }
            }
        }
        Ok(Value::Object(object))
    }

    pub(super) async fn array_expr(
        &self,
        env: &Env,
        elements: &[Option<ExprOrSpread>],
    ) -> JsResult<Value> {
        let mut values: Vec<Option<Value>> = Vec::with_capacity(elements.len());
        for e in elements {
            match e {
                None => values.push(None),
                Some(ExprOrSpread::Spread { argument, loc }) => {
                    let spread = self.eval(env, argument).await?;
                    let cursor =
                        iteration::iterate(&self.rt, &spread, Some(*loc), self.site(Some(*loc)))
                            .await?;
                    let Some(cursor) = cursor else {
                        return Err(type_error_at(
                            "Array spread requires a synchronous iterable.",
                            *loc,
                        ));
                    };
                    loop {
                        let step = cursor.next().await?;
                        if step.done {
                            break;
                        }
                        values.push(Some(step.value));
                    }
                }
                Some(ExprOrSpread::Expr(e)) => values.push(Some(self.eval(env, e).await?)),
            }
        }
        Ok(Value::Object(Obj::array_holes(
            &self.rt.builtins.array,
            values,
        )))
    }

    pub(super) async fn template(&self, env: &Env, t: &Template) -> JsResult<Value> {
        let mut output: Vec<u16> = Vec::new();
        for (index, quasi) in t.quasis.iter().enumerate() {
            let Some(cooked) = &quasi.cooked else {
                return Err(type_error_at("Invalid template literal quasi.", quasi.loc));
            };
            output.extend_from_slice(cooked);
            check_string_length(output.len())?;
            if let Some(e) = t.expressions.get(index) {
                let raw = self.eval(env, e).await?;
                let p = self.to_primitive_at(&raw, Hint::String, e.loc()).await?;
                output.extend_from_slice(coerce_to_string(&p).units());
                check_string_length(output.len())?;
            }
        }
        Ok(Value::String(JsStr::from_units(output)))
    }

    pub(super) async fn tagged_template(
        &self,
        env: &Env,
        tag: &Expr,
        quasi: &Template,
        node: Loc,
    ) -> JsResult<Value> {
        let (callable, this) = match tag {
            Expr::Member(m) => self.read_method(env, m).await?,
            other => (self.eval(env, other).await?, Value::Undefined),
        };
        let key = quasi as *const Template as usize;
        let existing = self.rt.templates.borrow().get(&key).cloned();
        let strings = match existing {
            Some(s) => s,
            None => {
                let array = &self.rt.builtins.array;
                let cooked: Vec<Value> = quasi
                    .quasis
                    .iter()
                    .map(|q| {
                        q.cooked
                            .as_ref()
                            .map(|c| Value::String(JsStr::from_rc(c.clone())))
                            .unwrap_or_default()
                    })
                    .collect();
                let strings = Obj::array(array, cooked);
                let raw: Vec<Value> = quasi
                    .quasis
                    .iter()
                    .map(|q| Value::String(JsStr::from_rc(q.raw.clone())))
                    .collect();
                define(
                    &strings,
                    "raw",
                    Value::Object(Obj::array(array, raw)),
                    FROZEN,
                );
                self.rt.templates.borrow_mut().insert(key, strings.clone());
                strings
            }
        };
        let mut args = vec![Value::Object(strings)];
        for e in &quasi.expressions {
            args.push(self.eval(env, e).await?);
        }
        self.call(callable, this, args, Some(node), Some(tag)).await
    }
}

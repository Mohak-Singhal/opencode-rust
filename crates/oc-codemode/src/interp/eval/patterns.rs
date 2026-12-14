//! Destructuring patterns for declarations, assignments, and parameters.

use futures::future::LocalBoxFuture;

use super::{BindMode, EvKey, Frame, MemberRef};
use crate::ast::{Expr, LitValue, Loc, ObjectPatMember, Pat};
use crate::interp::coerce::coerce_to_string;
use crate::interp::errors::{JsResult, type_error_at, unsupported_syntax};
use crate::interp::{Env, iteration};
use crate::object;
use crate::object::Obj;
use crate::value::{JsStr, PropKey, Value};

impl Frame {
    pub(super) fn declare_pattern<'a>(
        &'a self,
        env: &'a Env,
        pattern: &'a Pat,
        value: Value,
        mutable: bool,
        node: Loc,
        initialize: bool,
    ) -> LocalBoxFuture<'a, JsResult<()>> {
        Box::pin(async move {
            match pattern {
                Pat::Ident(i) => {
                    if initialize {
                        self.initialize(env, &i.name, value, node)
                    } else {
                        self.declare(env, &i.name, value, mutable, node)
                    }
                }
                Pat::Assign { left, right, .. } => {
                    let resolved = if value.is_undefined() {
                        self.eval_default(env, left, right).await?
                    } else {
                        value
                    };
                    self.declare_pattern(env, left, resolved, mutable, node, initialize)
                        .await
                }
                Pat::Object { properties, loc } => {
                    if value.is_nullish() {
                        return Err(type_error_at(
                            format!(
                                "Cannot destructure {} as it is {}.",
                                super::super::describe_value(&value),
                                coerce_to_string(&value)
                            ),
                            *loc,
                        ));
                    }
                    let mut consumed: Vec<PropKey> = Vec::new();
                    for property in properties {
                        match property {
                            ObjectPatMember::Rest {
                                argument,
                                loc: ploc,
                            } => {
                                let rest = Obj::ordinary(&self.rt.builtins.object);
                                let source = crate::stdlib::object::enumerable_source(
                                    &self.rt,
                                    "Object destructuring",
                                    &value,
                                    Some(*loc),
                                )?;
                                object::assign(&rest, &source, Some(&consumed))?;
                                self.declare_pattern(
                                    env,
                                    argument,
                                    Value::Object(rest),
                                    mutable,
                                    *ploc,
                                    initialize,
                                )
                                .await?;
                            }
                            ObjectPatMember::Prop(p) => {
                                let key = self.destructuring_key(env, &p.key).await?;
                                consumed.push(key.clone());
                                let item = self.destructured_property(&value, &key, p.loc).await?;
                                self.declare_pattern(
                                    env, &p.value, item, mutable, p.loc, initialize,
                                )
                                .await?;
                            }
                        }
                    }
                    Ok(())
                }
                Pat::Array { .. } => {
                    self.destructure_array(
                        env,
                        pattern,
                        value,
                        BindMode::Declare {
                            mutable,
                            initialize,
                        },
                    )
                    .await
                }
                other => Err(type_error_at(
                    format!("Unsupported binding pattern '{}'.", other.type_name()),
                    other.loc(),
                )),
            }
        })
    }

    pub(super) fn assign_pattern<'a>(
        &'a self,
        env: &'a Env,
        pattern: &'a Pat,
        value: Value,
        node: Loc,
    ) -> LocalBoxFuture<'a, JsResult<()>> {
        Box::pin(async move {
            match pattern {
                Pat::Ident(i) => {
                    self.assign_var(env, &i.name, value, i.loc)?;
                    Ok(())
                }
                Pat::Member(m) => {
                    self.modify_member(env, m, move |_| {
                        Box::pin(async move { Ok((true, value.clone(), value)) })
                    })
                    .await?;
                    Ok(())
                }
                Pat::Assign { left, right, .. } => {
                    let resolved = if value.is_undefined() {
                        self.eval_default(env, left, right).await?
                    } else {
                        value
                    };
                    self.assign_pattern(env, left, resolved, node).await
                }
                Pat::Object { properties, loc } => {
                    if value.is_nullish() {
                        return Err(type_error_at(
                            format!(
                                "Cannot destructure {} as it is {}.",
                                super::super::describe_value(&value),
                                coerce_to_string(&value)
                            ),
                            *loc,
                        ));
                    }
                    let mut consumed: Vec<PropKey> = Vec::new();
                    for property in properties {
                        match property {
                            ObjectPatMember::Rest {
                                argument,
                                loc: ploc,
                            } => {
                                let rest = Obj::ordinary(&self.rt.builtins.object);
                                let source = crate::stdlib::object::enumerable_source(
                                    &self.rt,
                                    "Object destructuring",
                                    &value,
                                    Some(*loc),
                                )?;
                                object::assign(&rest, &source, Some(&consumed))?;
                                self.assign_pattern(env, argument, Value::Object(rest), *ploc)
                                    .await?;
                            }
                            ObjectPatMember::Prop(p) => {
                                let key = self.destructuring_key(env, &p.key).await?;
                                consumed.push(key.clone());
                                let item = self.destructured_property(&value, &key, p.loc).await?;
                                self.assign_pattern(env, &p.value, item, p.loc).await?;
                            }
                        }
                    }
                    Ok(())
                }
                Pat::Array { .. } => {
                    self.destructure_array(env, pattern, value, BindMode::Assign)
                        .await
                }
                Pat::Rest { .. } => Err(type_error_at(
                    format!("Unsupported assignment pattern '{}'.", pattern.type_name()),
                    node,
                )),
            }
        })
    }

    async fn eval_default(&self, env: &Env, left: &Pat, right: &Expr) -> JsResult<Value> {
        match left {
            Pat::Ident(i) => self.eval_named(env, right, &i.name).await,
            _ => self.eval(env, right).await,
        }
    }

    fn consume<'a>(
        &'a self,
        env: &'a Env,
        mode: BindMode,
        target: &'a Pat,
        item: Value,
        ctx: Loc,
    ) -> LocalBoxFuture<'a, JsResult<()>> {
        match mode {
            BindMode::Declare {
                mutable,
                initialize,
            } => self.declare_pattern(env, target, item, mutable, ctx, initialize),
            BindMode::Assign => self.assign_pattern(env, target, item, ctx),
        }
    }

    async fn destructure_array(
        &self,
        env: &Env,
        pattern: &Pat,
        value: Value,
        mode: BindMode,
    ) -> JsResult<()> {
        let Pat::Array { elements, loc } = pattern else {
            unreachable!()
        };
        let cursor =
            iteration::iterate(&self.rt, &value, Some(*loc), self.site(Some(*loc))).await?;
        let Some(cursor) = cursor else {
            return Err(type_error_at(
                "Array destructuring requires a supported iterable value.",
                *loc,
            ));
        };
        let mut done = false;
        for element in elements {
            if done {
                let Some(element) = element else { continue };
                match element {
                    Pat::Rest {
                        argument,
                        loc: rloc,
                    } => {
                        let empty = Value::Object(Obj::array(&self.rt.builtins.array, Vec::new()));
                        self.consume(env, mode, argument, empty, *rloc).await?;
                        return Ok(());
                    }
                    other => {
                        self.consume(env, mode, other, Value::Undefined, other.loc())
                            .await?;
                        continue;
                    }
                }
            }
            let step = cursor.next().await?;
            done = step.done;
            let Some(element) = element else { continue };
            if let Pat::Rest {
                argument,
                loc: rloc,
            } = element
            {
                let mut rest = Vec::new();
                if !step.done {
                    rest.push(step.value);
                }
                while !done {
                    let next = cursor.next().await?;
                    done = next.done;
                    if !done {
                        rest.push(next.value);
                    }
                }
                self.consume(
                    env,
                    mode,
                    argument,
                    Value::Object(Obj::array(&self.rt.builtins.array, rest)),
                    *rloc,
                )
                .await?;
                return Ok(());
            }
            let item = if step.done {
                Value::Undefined
            } else {
                step.value
            };
            let result = self.consume(env, mode, element, item, *loc).await;
            if step.done {
                result?;
            } else {
                iteration::preserve_consumer_error(&cursor, result).await?;
            }
        }
        if !done {
            cursor.close().await?;
        }
        Ok(())
    }

    async fn destructuring_key(&self, env: &Env, key: &crate::ast::PropKey) -> JsResult<PropKey> {
        match key {
            crate::ast::PropKey::Computed(e) => {
                let v = self.eval(env, e).await?;
                Ok(self.to_property_key(v, e.loc()).await?.prop())
            }
            crate::ast::PropKey::Ident(i) => Ok(PropKey::Str(JsStr::from(&*i.name))),
            crate::ast::PropKey::Lit(l) => Ok(PropKey::Str(match &l.value {
                LitValue::String(s) => JsStr::from_rc(s.clone()),
                LitValue::Number(n) => JsStr::from(crate::number::to_string(*n)),
                LitValue::BigInt(b) => JsStr::from(&**b),
                LitValue::Bool(b) => JsStr::from(if *b { "true" } else { "false" }),
                LitValue::Null => JsStr::from("null"),
                LitValue::Regex { pattern, flags } => JsStr::from(format!("/{pattern}/{flags}")),
            })),
            crate::ast::PropKey::Private(i) => Err(unsupported_syntax("PrivateIdentifier", i.loc)),
        }
    }

    // One destructured property, read the way a member expression would read it.
    async fn destructured_property(
        &self,
        source: &Value,
        key: &PropKey,
        node: Loc,
    ) -> JsResult<Value> {
        let ekey = match key {
            PropKey::Str(s) => EvKey::Str(s.clone()),
            PropKey::Sym(s) => EvKey::Sym(*s),
        };
        match self.resolve_property(source, &ekey, node, node)? {
            MemberRef::Tool(t) => Ok(Value::Tool(t)),
            MemberRef::Value(v) => Ok(v),
            MemberRef::Prop {
                target,
                key,
                receiver,
            } => self.read_property(&target, &key, node, &receiver).await,
        }
    }
}

//! Member references: property resolution, reads, writes, and `delete`.

use std::rc::Rc;

use futures::future::LocalBoxFuture;

use super::{EvKey, Frame, MemberRef, primitive_key};
use crate::ast::{Expr, Loc, Member, MemberProp};
use crate::interp::Env;
use crate::interp::coerce::{Hint, coerce_to_string};
use crate::interp::errors::{
    JsResult, Thrown, invalid_data_at, locate, type_error_at, unsupported_syntax,
};
use crate::interp::references::reject_circular_insertion;
use crate::object;
use crate::object::{Obj, ObjKind, get_with_receiver, has, remove, set};
use crate::value::{JsStr, PropKey, ToolRef, Value};

impl Frame {
    pub(super) async fn member_reference(&self, env: &Env, node: &Member) -> JsResult<MemberRef> {
        if let Expr::Super(loc) = &*node.object {
            if let MemberProp::Private(i) = &node.property {
                return Err(unsupported_syntax("PrivateIdentifier", i.loc));
            }
            let Value::Object(base) = self.lookup(env, "[[superPrototype]]", *loc)? else {
                return Err(type_error_at("Super property is not available.", *loc));
            };
            let receiver = self.lookup(env, "this", *loc)?;
            let (key_value, property_loc) = match &node.property {
                MemberProp::Ident(i) => (Value::String(JsStr::from(&*i.name)), i.loc),
                MemberProp::Computed(e) => (self.eval(env, e).await?, e.loc()),
                MemberProp::Private(_) => unreachable!(),
            };
            let key = self.to_property_key(key_value, property_loc).await?;
            let mut reference =
                self.resolve_property(&Value::Object(base), &key, *loc, property_loc)?;
            if let MemberRef::Prop {
                receiver: actual, ..
            } = &mut reference
            {
                *actual = receiver;
            }
            return Ok(reference);
        }
        if let MemberProp::Private(i) = &node.property {
            return Err(unsupported_syntax("PrivateIdentifier", i.loc));
        }
        let object_value = self.eval(env, &node.object).await?;
        if object_value.is_nullish() && node.optional {
            return Err(Thrown::ShortCircuit);
        }
        let (key_value, property_loc) = match &node.property {
            MemberProp::Ident(i) => (Value::String(JsStr::from(&*i.name)), i.loc),
            MemberProp::Computed(e) => (self.eval(env, e).await?, e.loc()),
            MemberProp::Private(_) => unreachable!(),
        };
        // GetValue applies ToObject to the base before ToPropertyKey.
        if object_value.is_nullish() {
            return Err(type_error_at(
                format!(
                    "Cannot read properties of {} (reading '{}').",
                    coerce_to_string(&object_value),
                    coerce_to_string(&key_value)
                ),
                node.object.loc(),
            ));
        }
        let key = self.to_property_key(key_value, property_loc).await?;
        self.resolve_property(&object_value, &key, node.object.loc(), property_loc)
    }

    pub(super) fn resolve_property(
        &self,
        object_value: &Value,
        key: &EvKey,
        object_node: Loc,
        property_node: Loc,
    ) -> JsResult<MemberRef> {
        match object_value {
            Value::Tool(t) => {
                let EvKey::Str(s) = key else {
                    return Err(type_error_at(
                        "tools paths must use string property names.",
                        property_node,
                    ));
                };
                let mut path = t.path().to_vec();
                path.push(Rc::from(s.to_rust().as_str()));
                Ok(MemberRef::Tool(ToolRef::new(path)))
            }
            Value::Object(o) => Ok(MemberRef::Prop {
                target: o.clone(),
                key: key.prop(),
                receiver: object_value.clone(),
            }),
            Value::Undefined | Value::Null => Err(type_error_at(
                format!(
                    "Cannot read properties of {} (reading '{}').",
                    coerce_to_string(object_value),
                    key.prop().display()
                ),
                object_node,
            )),
            _ => {
                // Strings own length and indexes; every other primitive reads through its wrapper prototype.
                if let Value::String(s) = object_value {
                    let pk = key.prop();
                    if let PropKey::Str(k) = &pk {
                        if k.eq_str("length") {
                            return Ok(MemberRef::Value(Value::Number(s.len() as f64)));
                        }
                        if let Some(i) = object::parse_array_index(k) {
                            return Ok(MemberRef::Value(if i < s.len() {
                                Value::String(s.slice(i, i + 1))
                            } else {
                                Value::Undefined
                            }));
                        }
                    }
                }
                match self.rt.builtins.primitive_prototype(object_value) {
                    Some(proto) => Ok(MemberRef::Prop {
                        target: proto.clone(),
                        key: key.prop(),
                        receiver: object_value.clone(),
                    }),
                    None => Err(type_error_at(
                        "Cannot access a property on a non-object value.",
                        object_node,
                    )),
                }
            }
        }
    }

    pub(super) async fn read_reference(
        &self,
        target: &Obj,
        key: &PropKey,
        node: &Member,
        receiver: &Value,
    ) -> JsResult<Value> {
        // Reject unknown promise properties so a missing await cannot hide.
        if target.is_promise() && !has(target, key) {
            return Err(invalid_data_at(
                "This value is an un-awaited Promise; await it first - e.g. `const result = await load(...)`.",
                node.object.loc(),
            ));
        }
        self.read_property(target, key, node.loc, receiver).await
    }

    pub(super) async fn read_property(
        &self,
        target: &Obj,
        key: &PropKey,
        node: Loc,
        receiver: &Value,
    ) -> JsResult<Value> {
        if let Some((getter, _)) = object::js_accessor(target, key) {
            return match getter {
                Some(getter) => {
                    self.call(getter, receiver.clone(), Vec::new(), Some(node), None)
                        .await
                }
                None => Ok(Value::Undefined),
            };
        }
        get_with_receiver(target, key, receiver).map_err(|e| locate(e, Some(node)))
    }

    pub(super) async fn read_member(&self, env: &Env, node: &Member) -> JsResult<Value> {
        match self.member_reference(env, node).await? {
            MemberRef::Tool(t) => Ok(Value::Tool(t)),
            MemberRef::Value(v) => Ok(v),
            MemberRef::Prop {
                target,
                key,
                receiver,
            } => self.read_reference(&target, &key, node, &receiver).await,
        }
    }

    pub(super) async fn delete(&self, env: &Env, argument: &Expr) -> JsResult<Value> {
        let target = match argument {
            Expr::Chain { expression, .. } => &**expression,
            other => other,
        };
        if let Expr::Ident(_) = target {
            return Err(type_error_at(
                "Only data fields may be deleted.",
                argument.loc(),
            ));
        }
        let Expr::Member(m) = target else {
            self.eval(env, target).await?;
            return Ok(Value::Bool(true));
        };
        let reference = match self.member_reference(env, m).await {
            Err(Thrown::ShortCircuit) => return Ok(Value::Bool(true)),
            other => other?,
        };
        match reference {
            MemberRef::Prop {
                target: t,
                key,
                receiver,
            } if matches!(&receiver, Value::Object(r) if Obj::ptr_eq(r, &t)) => {
                if remove(&t, &key) {
                    Ok(Value::Bool(true))
                } else {
                    Err(type_error_at(
                        format!("Cannot delete property '{}'.", key.display()),
                        m.loc,
                    ))
                }
            }
            _ => Err(invalid_data_at("Only data fields may be deleted.", m.loc)),
        }
    }

    // Resolve side-effecting object and key expressions exactly once.
    pub(super) async fn modify_member<'a>(
        &'a self,
        env: &'a Env,
        node: &'a Member,
        compute: impl FnOnce(Value) -> LocalBoxFuture<'a, JsResult<(bool, Value, Value)>>,
    ) -> JsResult<Value> {
        let reference = match self.member_reference(env, node).await {
            Err(Thrown::ShortCircuit) => {
                return Err(type_error_at("Only data fields may be assigned.", node.loc));
            }
            other => other?,
        };
        let MemberRef::Prop {
            target,
            key,
            receiver,
        } = reference
        else {
            return Err(type_error_at("Only data fields may be assigned.", node.loc));
        };
        if !matches!(&receiver, Value::Object(_)) {
            return Err(type_error_at(
                format!(
                    "Cannot create property '{}' on {} '{}'.",
                    key.display(),
                    receiver.js_typeof(),
                    coerce_to_string(&receiver)
                ),
                node.loc,
            ));
        }
        let current = self.read_reference(&target, &key, node, &receiver).await?;
        let (write, next, result) = compute(current).await?;
        if write {
            self.assign_to_reference(&target, &key, &receiver, next, node.loc)
                .await?;
        }
        Ok(result)
    }

    async fn assign_to_reference(
        &self,
        target: &Obj,
        key: &PropKey,
        receiver: &Value,
        next: Value,
        node: Loc,
    ) -> JsResult<()> {
        if let Some((_, setter)) = object::js_accessor(target, key) {
            let Some(setter) = setter else {
                if matches!(receiver, Value::Object(object) if matches!(object.kind(), ObjKind::URL(_)))
                    && key.as_str().is_some_and(|name| name.eq_str("origin"))
                {
                    return Err(type_error_at(
                        "Cannot set property 'origin' of a URL which has only a getter.",
                        node,
                    ));
                }
                return Err(type_error_at(
                    format!("Cannot assign to read only property '{}'.", key.display()),
                    node,
                ));
            };
            self.call(setter, receiver.clone(), vec![next], Some(node), None)
                .await?;
            return Ok(());
        }
        let Value::Object(target) = receiver else {
            return Err(type_error_at("Only data fields may be assigned.", node));
        };
        let label = if target.is_array() {
            "Array assignment result"
        } else {
            "Object assignment result"
        };
        let written = reject_circular_insertion(target, &next, label)
            .and_then(|_| set(target, key, next))
            .map_err(|e| locate(e, Some(node)))?;
        if written {
            return Ok(());
        }
        if matches!(receiver, Value::Object(object) if matches!(object.kind(), ObjKind::URL(_)))
            && key.as_str().is_some_and(|name| name.eq_str("origin"))
        {
            return Err(type_error_at(
                "Cannot set property 'origin' of a URL which has only a getter.",
                node,
            ));
        }
        Err(type_error_at(
            format!("Cannot assign to read only property '{}'.", key.display()),
            node,
        ))
    }

    // ToPropertyKey: a data object converts through its own `toString`/`valueOf` first.
    pub(super) async fn to_property_key(&self, value: Value, node: Loc) -> JsResult<EvKey> {
        if !matches!(value, Value::Object(_)) {
            return Ok(primitive_key(&value));
        }
        let p = self.to_primitive_at(&value, Hint::String, node).await?;
        Ok(primitive_key(&p))
    }
}

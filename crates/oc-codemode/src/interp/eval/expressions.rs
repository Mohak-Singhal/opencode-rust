//! Expression evaluation: operators, assignment, calls, literals, and templates.

use futures::future::LocalBoxFuture;

use super::operators::{apply_binary_operator, is_primitive_operator};
use super::{EvKey, Frame, MemberRef, callee_description, instanceof_value, literal, literal_key};
use crate::ast::{
    AssignOp, BinaryOp, Expr, ExprOrSpread, LitValue, Loc, LogicalOp, Member, ObjectMember, Pat,
    PropKind, Template, UnaryOp, UpdateOp,
};
use crate::interp::coerce::{Hint, coerce_to_number, coerce_to_string, to_primitive};
use crate::interp::errors::{
    JsResult, Thrown, invalid_data_at, locate, type_error_at, unsupported_syntax,
};
use crate::interp::limits::check_string_length;
use crate::interp::{Env, iteration};
use crate::object;
use crate::object::{FROZEN, Obj, ObjKind, define, has};
use crate::value::{JsStr, Sym, Value};

impl Frame {
    pub fn eval<'a>(&'a self, env: &'a Env, node: &'a Expr) -> LocalBoxFuture<'a, JsResult<Value>> {
        // Cheap nodes skip allocation; every other kind boxes only its own state.
        let ready = |r: JsResult<Value>| -> LocalBoxFuture<'a, JsResult<Value>> {
            Box::pin(std::future::ready(r))
        };
        match node {
            Expr::Lit(l) => match &l.value {
                LitValue::Regex { pattern, flags } => ready(
                    crate::stdlib::regexp::construct_regexp_literal(&self.rt, pattern, flags)
                        .map(Value::Object),
                ),
                _ => ready(literal(l)),
            },
            Expr::Ident(i) => ready(self.lookup(env, &i.name, i.loc)),
            Expr::This(loc) => ready(self.lookup(env, "this", *loc)),
            Expr::Binary {
                op,
                left,
                right,
                loc,
            } => Box::pin(self.binary(env, *op, left, right, *loc)),
            Expr::Logical {
                op, left, right, ..
            } => Box::pin(async move {
                let l = self.eval(env, left).await?;
                let take_left = match op {
                    LogicalOp::And => !l.truthy(),
                    LogicalOp::Or => l.truthy(),
                    LogicalOp::Nullish => !l.is_nullish(),
                };
                if take_left {
                    Ok(l)
                } else {
                    self.eval(env, right).await
                }
            }),
            Expr::Unary { op, argument, loc } => Box::pin(self.unary(env, *op, argument, *loc)),
            Expr::Assign {
                op,
                left,
                right,
                loc,
            } => Box::pin(self.assign(env, *op, left, right, *loc)),
            Expr::Sequence { expressions, .. } => Box::pin(async move {
                let mut result = Value::Undefined;
                for e in expressions {
                    result = self.eval(env, e).await?;
                }
                Ok(result)
            }),
            Expr::Call {
                callee,
                arguments,
                optional,
                loc,
            } => Box::pin(self.call_expr(env, callee, arguments, *optional, *loc)),
            Expr::Function(f) => ready(Ok(self.create_function(env, f, None))),
            Expr::Class(c) => Box::pin(self.class_value(env, c)),
            Expr::Member(m) => Box::pin(self.read_member(env, m)),
            Expr::Chain { expression, .. } => Box::pin(async move {
                match self.eval(env, expression).await {
                    Err(Thrown::ShortCircuit) => Ok(Value::Undefined),
                    other => other,
                }
            }),
            Expr::Object { properties, .. } => Box::pin(self.object_expr(env, properties)),
            Expr::Array { elements, .. } => Box::pin(self.array_expr(env, elements)),
            Expr::Template(t) => Box::pin(self.template(env, t)),
            Expr::TaggedTemplate { tag, quasi, loc } => {
                Box::pin(self.tagged_template(env, tag, quasi, *loc))
            }
            Expr::Conditional {
                test,
                consequent,
                alternate,
                ..
            } => Box::pin(async move {
                if self.eval(env, test).await?.truthy() {
                    self.eval(env, consequent).await
                } else {
                    self.eval(env, alternate).await
                }
            }),
            Expr::Update {
                op,
                prefix,
                argument,
                loc,
            } => Box::pin(self.update(env, *op, *prefix, argument, *loc)),
            // Await always suspends, including for plain values.
            Expr::Await { argument, loc } => Box::pin(async move {
                let value = self.eval(env, argument).await?;
                self.await_value(value, Some(*loc)).await
            }),
            Expr::Yield {
                argument,
                delegate,
                loc,
            } => Box::pin(self.yield_expr(env, argument, *delegate, *loc)),
            Expr::New {
                callee,
                arguments,
                loc,
            } => Box::pin(self.new_expr(env, callee, arguments, *loc)),
            Expr::Super(loc) => ready(Err(unsupported_syntax("Super", *loc))),
            Expr::PrivateName(i) => ready(Err(unsupported_syntax("PrivateIdentifier", i.loc))),
            Expr::Import {
                source,
                options,
                loc,
            } => Box::pin(self.import_expr(env, source, options, *loc)),
            Expr::Unsupported { kind, loc } => ready(Err(unsupported_syntax(kind, *loc))),
        }
    }

    async fn new_expr(
        &self,
        env: &Env,
        callee: &Expr,
        arguments: &[ExprOrSpread],
        loc: Loc,
    ) -> JsResult<Value> {
        let value = self.eval(env, callee).await?;
        if let Value::Object(class_fn) = &value
            && matches!(
                object::get_str(class_fn, "[[classConstructor]]"),
                Ok(Value::Bool(true))
            )
        {
            let args = self.call_arguments(env, arguments).await?;
            let Value::Object(prototype) = object::get_str(class_fn, "prototype")? else {
                return Err(type_error_at("Class prototype is not an object.", loc));
            };
            let instance = Obj::new(Some(prototype), ObjKind::Ordinary);
            return self
                .construct_class(class_fn, Value::Object(instance), args, loc, callee)
                .await;
        }
        let construct = match &value {
            Value::Object(o) => o.native_fn().and_then(|n| n.construct.clone()),
            _ => None,
        };
        let Some(construct) = construct else {
            let name =
                callee_description(Some(callee)).unwrap_or_else(|| "The called value".into());
            let message = match &value {
                Value::Object(o) if o.closure().is_some() => format!(
                    "{name} cannot be constructed: user-defined constructors and classes are not supported. Call it as a function that returns a plain object instead."
                ),
                Value::Object(o) if o.native_fn().is_some() => {
                    format!(
                        "new {name}(...) is not supported; call {name}(...) without new instead."
                    )
                }
                _ => format!("{name} is not a constructor."),
            };
            return Err(type_error_at(message, loc));
        };
        let args = self.call_arguments(env, arguments).await?;
        let Value::Object(target) = value else {
            unreachable!()
        };
        let site = self.site(Some(loc));
        construct(&self.rt, site, args, target)
            .resolve()
            .await
            .map_err(|e| locate(e, Some(loc)))
    }

    async fn binary(
        &self,
        env: &Env,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        node: Loc,
    ) -> JsResult<Value> {
        if let Expr::PrivateName(i) = left {
            return Err(unsupported_syntax("PrivateIdentifier", i.loc));
        }
        let lhs = self.eval(env, left).await?;
        let rhs = self.eval(env, right).await?;
        if op == BinaryOp::InstanceOf {
            return instanceof_value(&lhs, &rhs, node).map(Value::Bool);
        }
        if matches!(lhs, Value::Object(_)) || matches!(rhs, Value::Object(_)) {
            return Box::pin(self.apply_operator(op, lhs, rhs, node)).await;
        }
        apply_binary_operator(op, &lhs, &rhs, node)
    }

    pub(super) async fn to_primitive_at(
        &self,
        value: &Value,
        hint: Hint,
        node: Loc,
    ) -> JsResult<Value> {
        to_primitive(&self.rt, value, hint, self.site(Some(node)))
            .await
            .map_err(|e| locate(e, Some(node)))
    }

    // Arithmetic, relational, and bitwise operators convert both operands first, left then right.
    async fn apply_operator(
        &self,
        op: BinaryOp,
        lhs: Value,
        rhs: Value,
        node: Loc,
    ) -> JsResult<Value> {
        let l_obj = matches!(lhs, Value::Object(_));
        let r_obj = matches!(rhs, Value::Object(_));
        if !(l_obj || r_obj) {
            return apply_binary_operator(op, &lhs, &rhs, node);
        }
        let equality = matches!(op, BinaryOp::Eq | BinaryOp::NotEq);
        if op == BinaryOp::In
            && let (Value::Object(l), Value::Object(r)) = (&lhs, &rhs)
            && !l.is_opaque()
        {
            let key = self.to_property_key(lhs.clone(), node).await?;
            return Ok(Value::Bool(has(r, &key.prop())));
        }
        let other = if l_obj { &rhs } else { &lhs };
        let other_primitive = !matches!(
            other,
            Value::Undefined | Value::Null | Value::Object(_) | Value::Tool(_)
        );
        let converts = is_primitive_operator(op) || (equality && other_primitive);
        if !converts {
            return apply_binary_operator(op, &lhs, &rhs, node);
        }
        let hint = if op == BinaryOp::Add || equality {
            Hint::Default
        } else {
            Hint::Number
        };
        let l = self.to_primitive_at(&lhs, hint, node).await?;
        let r = self.to_primitive_at(&rhs, hint, node).await?;
        apply_binary_operator(op, &l, &r, node)
    }

    async fn unary(&self, env: &Env, op: UnaryOp, argument: &Expr, node: Loc) -> JsResult<Value> {
        if op == UnaryOp::Delete {
            return self.delete(env, argument).await;
        }
        // Undeclared names short-circuit, but declared TDZ bindings must still throw.
        if op == UnaryOp::Typeof
            && let Expr::Ident(i) = argument
            && env.lookup(&i.name).is_none()
        {
            return Ok(Value::str("undefined"));
        }
        let value = self.eval(env, argument).await?;
        match op {
            UnaryOp::Typeof => return Ok(Value::str(value.js_typeof())),
            UnaryOp::Not => return Ok(Value::Bool(!value.truthy())),
            UnaryOp::Void => return Ok(Value::Undefined),
            _ => {}
        }
        let operand = self.to_primitive_at(&value, Hint::Number, node).await?;
        if super::super::references::is_opaque(&operand) {
            return Err(invalid_data_at(
                "Unary operators require data values.",
                node,
            ));
        }
        if let Value::BigInt(n) = &operand {
            return crate::stdlib::bigint::unary(op, n).map_err(|e| locate(e, Some(node)));
        }
        let n = coerce_to_number(&operand);
        Ok(Value::Number(match op {
            UnaryOp::Plus => n,
            UnaryOp::Minus => -n,
            UnaryOp::BitNot => !crate::number::to_int32(n) as f64,
            _ => unreachable!(),
        }))
    }

    async fn assign(
        &self,
        env: &Env,
        op: AssignOp,
        left: &Pat,
        right: &Expr,
        node: Loc,
    ) -> JsResult<Value> {
        if let AssignOp::Logical(lop) = op {
            return self.logical_assign(env, lop, left, right).await;
        }
        if op == AssignOp::Assign && matches!(left, Pat::Object { .. } | Pat::Array { .. }) {
            let value = self.eval(env, right).await?;
            self.assign_pattern(env, left, value.clone(), node).await?;
            return Ok(value);
        }
        match left {
            Pat::Ident(i) => {
                if let AssignOp::Compound(bop) = op {
                    let current = self.lookup(env, &i.name, i.loc)?;
                    let r = self.eval(env, right).await?;
                    let next =
                        if matches!(current, Value::Object(_)) || matches!(r, Value::Object(_)) {
                            Box::pin(self.apply_operator(bop, current, r, node)).await?
                        } else {
                            apply_binary_operator(bop, &current, &r, node)?
                        };
                    return self.assign_var(env, &i.name, next, i.loc);
                }
                let value = self.eval_named(env, right, &i.name).await?;
                self.assign_var(env, &i.name, value, i.loc)
            }
            Pat::Member(m) => {
                self.modify_member(env, m, move |current| {
                    Box::pin(async move {
                        let r = self.eval(env, right).await?;
                        match op {
                            AssignOp::Compound(bop) => {
                                let next = self.apply_operator(bop, current, r, node).await?;
                                Ok((true, next.clone(), next))
                            }
                            _ => Ok((true, r.clone(), r)),
                        }
                    })
                })
                .await
            }
            other => Err(type_error_at(
                "Assignment target must be an Identifier or MemberExpression.",
                other.loc(),
            )),
        }
    }

    async fn logical_assign(
        &self,
        env: &Env,
        op: LogicalOp,
        left: &Pat,
        right: &Expr,
    ) -> JsResult<Value> {
        let should = move |current: &Value| match op {
            LogicalOp::Nullish => current.is_nullish(),
            LogicalOp::Or => !current.truthy(),
            LogicalOp::And => current.truthy(),
        };
        match left {
            Pat::Ident(i) => {
                let current = self.lookup(env, &i.name, i.loc)?;
                if !should(&current) {
                    return Ok(current);
                }
                let value = self.eval_named(env, right, &i.name).await?;
                self.assign_var(env, &i.name, value, i.loc)
            }
            Pat::Member(m) => {
                self.modify_member(env, m, move |current| {
                    Box::pin(async move {
                        if should(&current) {
                            let r = self.eval(env, right).await?;
                            Ok((true, r.clone(), r))
                        } else {
                            Ok((false, current.clone(), current))
                        }
                    })
                })
                .await
            }
            other => Err(type_error_at(
                "Assignment target must be an Identifier or MemberExpression.",
                other.loc(),
            )),
        }
    }

    async fn update(
        &self,
        env: &Env,
        op: UpdateOp,
        prefix: bool,
        argument: &Expr,
        _node: Loc,
    ) -> JsResult<Value> {
        let increment = if op == UpdateOp::Increment { 1.0 } else { -1.0 };
        let symbol = if op == UpdateOp::Increment {
            "++"
        } else {
            "--"
        };
        let operand = move |current: &Value, loc: Loc| -> JsResult<f64> {
            if super::super::references::is_opaque(current) {
                return Err(invalid_data_at(
                    format!("'{symbol}' requires a data value."),
                    loc,
                ));
            }
            Ok(coerce_to_number(current))
        };
        match argument {
            Expr::Ident(i) => {
                let current = self.lookup(env, &i.name, i.loc)?;
                let current = if matches!(current, Value::Object(_)) {
                    self.to_primitive_at(&current, Hint::Number, i.loc).await?
                } else {
                    current
                };
                if let Value::BigInt(n) = &current {
                    let delta = if increment > 0.0 { 1 } else { -1 };
                    let next = crate::stdlib::bigint::checked(
                        n.as_ref() + num_bigint::BigInt::from(delta),
                    )?;
                    self.assign_var(env, &i.name, next.clone(), i.loc)?;
                    return Ok(if prefix { next } else { current });
                }
                let before = operand(&current, i.loc)?;
                let next = before + increment;
                self.assign_var(env, &i.name, Value::Number(next), i.loc)?;
                Ok(Value::Number(if prefix { next } else { before }))
            }
            Expr::Member(m) => {
                let loc = m.loc;
                self.modify_member(env, m, move |current| {
                    Box::pin(async move {
                        let primitive = self.to_primitive_at(&current, Hint::Number, loc).await?;
                        if let Value::BigInt(n) = &primitive {
                            let delta = if increment > 0.0 { 1 } else { -1 };
                            let next = crate::stdlib::bigint::checked(
                                n.as_ref() + num_bigint::BigInt::from(delta),
                            )?;
                            return Ok((true, next.clone(), if prefix { next } else { primitive }));
                        }
                        let value = operand(&primitive, loc)?;
                        let next = value + increment;
                        Ok((
                            true,
                            Value::Number(next),
                            Value::Number(if prefix { next } else { value }),
                        ))
                    })
                })
                .await
            }
            other => Err(type_error_at(
                "Update target must be an Identifier or MemberExpression.",
                other.loc(),
            )),
        }
    }

    // EvaluateCall: a member callee supplies its base object as `this`; anything else calls with undefined.
    async fn call_expr(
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

    async fn read_method(&self, env: &Env, node: &Member) -> JsResult<(Value, Value)> {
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

    async fn object_expr(&self, env: &Env, properties: &[ObjectMember]) -> JsResult<Value> {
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

    async fn array_expr(&self, env: &Env, elements: &[Option<ExprOrSpread>]) -> JsResult<Value> {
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

    async fn template(&self, env: &Env, t: &Template) -> JsResult<Value> {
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

    async fn tagged_template(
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

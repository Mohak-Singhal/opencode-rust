//! Function and class value creation, class fields, and class construction.

use std::cell::RefCell;
use std::rc::Rc;

use super::{Frame, class_key_expr, field_assignment, literal_key};
use crate::ast::{Block, Class, Expr, Function, FunctionBody, FunctionKind, Loc, Pat, PropKind};
use crate::interp::errors::{JsResult, type_error_at, unsupported_syntax};
use crate::interp::function::{Closure, FuncImpl, make_function};
use crate::interp::{Binding, Env, new_env};
use crate::object;
use crate::object::{HIDDEN, Obj, ObjKind, define};
use crate::value::{PropKey, Value};

/// The environment class methods close over: super prototype/constructor and `new.target`.
fn class_method_env(
    class_env: &Env,
    parent_prototype: Option<Obj>,
    parent_constructor: Option<Obj>,
    class_fn: &Obj,
) -> Env {
    let method_env = new_env(Some(class_env));
    method_env.set_binding(
        Rc::from("[[superPrototype]]"),
        Binding {
            mutable: false,
            value: parent_prototype
                .map(Value::Object)
                .unwrap_or(Value::Undefined),
            initialized: true,
        },
    );
    method_env.set_binding(
        Rc::from("[[superConstructor]]"),
        Binding {
            mutable: false,
            value: parent_constructor
                .map(Value::Object)
                .unwrap_or(Value::Undefined),
            initialized: true,
        },
    );
    method_env.set_binding(
        Rc::from("[[newTarget]]"),
        Binding {
            mutable: false,
            value: Value::Object(class_fn.clone()),
            initialized: true,
        },
    );
    method_env
}

impl Frame {
    pub(super) fn create_function(
        &self,
        env: &Env,
        node: &Rc<Function>,
        name: Option<&str>,
    ) -> Value {
        let b = &self.rt.builtins;
        let name = match name {
            Some(n) => n.to_string(),
            None => match node.kind {
                FunctionKind::Arrow => String::new(),
                _ => node
                    .id
                    .as_ref()
                    .map(|i| i.name.to_string())
                    .unwrap_or_default(),
            },
        };
        let length = node
            .params
            .iter()
            .position(|p| matches!(p, Pat::Assign { .. } | Pat::Rest { .. }))
            .unwrap_or(node.params.len());
        let closure = Rc::new(Closure {
            func: node.clone(),
            env: RefCell::new(Some(env.clone())),
        });
        let f = make_function(
            &b.function,
            &name,
            length,
            FuncImpl::Closure(closure.clone()),
        );
        // Each generator function gets its own prototype, so `g() instanceof g` holds as in JS.
        if node.is_generator {
            let proto = Obj::ordinary(if node.is_async {
                &b.async_generator
            } else {
                &b.generator
            });
            define(&f, "prototype", Value::Object(proto), HIDDEN);
        }
        // The body of a named function expression sees its own name, read-only.
        if node.kind == FunctionKind::Expression
            && let Some(id) = &node.id
        {
            let own = new_env(Some(env));
            own.set_binding(
                id.name.clone(),
                Binding {
                    mutable: false,
                    value: Value::Object(f.clone()),
                    initialized: true,
                },
            );
            *closure.env.borrow_mut() = Some(own);
        }
        Value::Object(f)
    }

    /// Evaluate the `extends` expression, rejecting non-constructors and unsupported built-in bases.
    async fn class_parent(&self, env: &Env, class: &Class) -> JsResult<Option<Obj>> {
        Ok(if let Some(parent_expr) = &class.super_class {
            let Value::Object(parent) = self.eval(env, parent_expr).await? else {
                return Err(type_error_at(
                    "Class extends value is not a constructor or null.",
                    parent_expr.loc(),
                ));
            };
            if self.rt.compatibility == crate::codemode::CompatibilityProfile::OpenCodeV242
                && let Value::String(name) = object::get_str(&parent, "name")?
                && ["Array", "Map", "Set"]
                    .iter()
                    .any(|builtin| name.eq_str(builtin))
            {
                return Err(type_error_at(
                    format!(
                        "Extending the built-in {} is not supported. Only classes and Error types can be extended.",
                        name.to_rust()
                    ),
                    parent_expr.loc(),
                ));
            }
            Some(parent)
        } else {
            None
        })
    }

    /// Define methods and accessors, run static initializers, and store the instance field initializer.
    async fn define_class_elements(
        &self,
        env: &Env,
        class: &Class,
        class_fn: &Obj,
        prototype: &Obj,
        method_env: &Env,
    ) -> JsResult<()> {
        let mut instance_fields = Vec::new();
        for element in &class.elements {
            if element.static_block.is_some() {
                return Err(unsupported_syntax("StaticBlock", element.loc));
            }
            let key_ast = element.key.as_ref().expect("non-block class element key");
            if element.is_constructor {
                continue;
            }
            let key = match key_ast {
                crate::ast::PropKey::Ident(i) => PropKey::str(&i.name),
                crate::ast::PropKey::Lit(l) => literal_key(l)?.prop(),
                crate::ast::PropKey::Computed(expr) => self
                    .to_property_key(self.eval(env, expr).await?, expr.loc())
                    .await?
                    .prop(),
                crate::ast::PropKey::Private(i) => {
                    return Err(unsupported_syntax("PrivateIdentifier", i.loc));
                }
            };
            if element.is_method
                && let Some(Expr::Function(method)) = &element.value
            {
                let target = if element.is_static {
                    &class_fn
                } else {
                    &prototype
                };
                let function = self.create_function(&method_env, method, None);
                match element.kind {
                    PropKind::Init => define(target, key, function, object::DATA),
                    PropKind::Get => object::define_js_accessor(target, key, Some(function), None),
                    PropKind::Set => object::define_js_accessor(target, key, None, Some(function)),
                }
                continue;
            }
            if element.kind != PropKind::Init {
                return Err(unsupported_syntax("MethodDefinition", element.loc));
            }
            let key_expr = class_key_expr(key, element.loc)?;
            let statement = field_assignment(key_expr, element.value.clone(), element.loc);
            if element.is_static {
                let init = Rc::new(Function {
                    kind: FunctionKind::Expression,
                    id: None,
                    params: Vec::new(),
                    body: FunctionBody::Block(Block {
                        body: vec![statement],
                        loc: element.loc,
                    }),
                    is_async: false,
                    is_generator: false,
                    loc: element.loc,
                });
                let init = self.create_function(&method_env, &init, None);
                self.call(
                    init,
                    Value::Object(class_fn.clone()),
                    Vec::new(),
                    Some(element.loc),
                    None,
                )
                .await?;
            } else {
                instance_fields.push(statement);
            }
        }
        if !instance_fields.is_empty() {
            let init = Rc::new(Function {
                kind: FunctionKind::Expression,
                id: None,
                params: Vec::new(),
                body: FunctionBody::Block(Block {
                    body: instance_fields,
                    loc: class.loc,
                }),
                is_async: false,
                is_generator: false,
                loc: class.loc,
            });
            define(
                &class_fn,
                "[[instanceFields]]",
                self.create_function(&method_env, &init, None),
                HIDDEN,
            );
        }
        Ok(())
    }

    pub(super) async fn class_value(&self, env: &Env, class: &Class) -> JsResult<Value> {
        let parent_constructor = self.class_parent(env, class).await?;
        let parent_prototype = parent_constructor
            .as_ref()
            .map(|p| match object::get_str(p, "prototype")? {
                Value::Object(proto) => Ok(Some(proto)),
                _ => Err(type_error_at(
                    "Class extends value has no object prototype.",
                    class.loc,
                )),
            })
            .transpose()?
            .flatten();

        let empty = Rc::new(Function {
            kind: FunctionKind::Expression,
            id: class.id.clone(),
            params: Vec::new(),
            body: FunctionBody::Block(Block {
                body: Vec::new(),
                loc: class.loc,
            }),
            is_async: false,
            is_generator: false,
            loc: class.loc,
        });
        let explicit_constructor = class.elements.iter().find_map(|element| {
            if element.is_constructor
                && let Some(Expr::Function(f)) = &element.value
            {
                return Some(f.clone());
            }
            None
        });
        let constructor = explicit_constructor.clone().unwrap_or(empty.clone());
        let name = class.id.as_ref().map(|id| id.name.as_ref());
        let class_env = new_env(Some(env));
        let Value::Object(class_fn) = self.create_function(&class_env, &empty, name) else {
            unreachable!()
        };
        if let Some(id) = &class.id {
            class_env.set_binding(
                id.name.clone(),
                Binding {
                    mutable: false,
                    value: Value::Object(class_fn.clone()),
                    initialized: true,
                },
            );
        }
        if let Some(parent) = &parent_constructor {
            class_fn.set_proto(Some(parent.clone()));
        }
        let prototype = Obj::new(parent_prototype.clone(), ObjKind::Ordinary);
        define(
            &class_fn,
            "prototype",
            Value::Object(prototype.clone()),
            HIDDEN,
        );
        define(
            &prototype,
            "constructor",
            Value::Object(class_fn.clone()),
            HIDDEN,
        );
        define(&class_fn, "[[classConstructor]]", Value::Bool(true), HIDDEN);
        define(
            &class_fn,
            "[[defaultDerived]]",
            Value::Bool(explicit_constructor.is_none() && parent_constructor.is_some()),
            HIDDEN,
        );
        define(
            &class_fn,
            "[[classParent]]",
            parent_constructor
                .clone()
                .map(Value::Object)
                .unwrap_or(Value::Undefined),
            HIDDEN,
        );
        let method_env =
            class_method_env(&class_env, parent_prototype, parent_constructor, &class_fn);
        let constructor_body =
            self.create_function(&method_env, &constructor, Some(name.unwrap_or("")));
        if let Value::Object(body) = &constructor_body {
            define(body, "[[classConstructorBody]]", Value::Bool(true), HIDDEN);
        }
        define(&class_fn, "[[classBody]]", constructor_body, HIDDEN);

        self.define_class_elements(env, class, &class_fn, &prototype, &method_env)
            .await?;
        Ok(Value::Object(class_fn))
    }

    pub(super) async fn initialize_class_fields(
        &self,
        class_fn: &Obj,
        this: Value,
        node: Loc,
    ) -> JsResult<Value> {
        match object::get_str(class_fn, "[[instanceFields]]")? {
            Value::Undefined => Ok(Value::Undefined),
            init => self.call(init, this, Vec::new(), Some(node), None).await,
        }
    }

    pub(super) async fn construct_class(
        &self,
        class_fn: &Obj,
        this: Value,
        args: Vec<Value>,
        node: Loc,
        callee: &Expr,
    ) -> JsResult<Value> {
        let default_derived = matches!(
            object::get_str(class_fn, "[[defaultDerived]]"),
            Ok(Value::Bool(true))
        );
        let parent = object::get_str(class_fn, "[[classParent]]")?;
        let receiver = if default_derived {
            match parent {
                Value::Object(parent)
                    if matches!(
                        object::get_str(&parent, "[[classConstructor]]"),
                        Ok(Value::Bool(true))
                    ) =>
                {
                    Box::pin(self.construct_class(&parent, this, args.clone(), node, callee))
                        .await?
                }
                Value::Object(parent) => {
                    let Some(construct) = parent
                        .native_fn()
                        .and_then(|native| native.construct.clone())
                    else {
                        return Err(type_error_at(
                            "Super constructor is not constructible.",
                            node,
                        ));
                    };
                    construct(
                        &self.rt,
                        self.site(Some(node)),
                        args.clone(),
                        class_fn.clone(),
                    )
                    .resolve()
                    .await?
                }
                _ => this,
            }
        } else {
            if matches!(parent, Value::Undefined) {
                self.initialize_class_fields(class_fn, this.clone(), node)
                    .await?;
            }
            this
        };
        if default_derived {
            self.initialize_class_fields(class_fn, receiver.clone(), node)
                .await?;
        }
        let body = object::get_str(class_fn, "[[classBody]]")?;
        let result = self
            .call(body, receiver.clone(), args, Some(node), Some(callee))
            .await?;
        Ok(if matches!(result, Value::Object(_)) {
            result
        } else {
            receiver
        })
    }

    // NamedEvaluation: an anonymous function definition takes the name of what it is assigned to.
    pub(super) async fn eval_named(&self, env: &Env, node: &Expr, name: &str) -> JsResult<Value> {
        if let Expr::Function(f) = node
            && (f.kind == FunctionKind::Arrow || f.id.is_none())
        {
            return Ok(self.create_function(env, f, Some(name)));
        }
        self.eval(env, node).await
    }
}

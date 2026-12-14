//! ESTree rendering of functions and classes.

use super::expressions::{expr, prop_key};
use super::patterns::pat;
use super::statements::stmt;
use super::{block, ident, node, opt};
use crate::ast::*;
use serde_json::{Value, json};

pub(super) fn function(f: &Function) -> Value {
    let ty = match f.kind {
        FunctionKind::Declaration => "FunctionDeclaration",
        FunctionKind::Expression => "FunctionExpression",
        FunctionKind::Arrow => "ArrowFunctionExpression",
    };
    let mut n = node(ty, f.loc);
    n.insert("id".into(), opt(&f.id, ident));
    n.insert(
        "expression".into(),
        json!(matches!(f.body, FunctionBody::Expr(_))),
    );
    n.insert("generator".into(), json!(f.is_generator));
    n.insert("async".into(), json!(f.is_async));
    n.insert(
        "params".into(),
        Value::Array(f.params.iter().map(pat).collect()),
    );
    n.insert(
        "body".into(),
        match &f.body {
            FunctionBody::Block(b) => block(b),
            FunctionBody::Expr(e) => expr(e),
        },
    );
    Value::Object(n)
}

pub(super) fn class(c: &Class, ty: &str) -> Value {
    let mut n = node(ty, c.loc);
    n.insert("id".into(), opt(&c.id, ident));
    n.insert("superClass".into(), opt(&c.super_class, |s| expr(s)));
    let mut body = node("ClassBody", c.body_loc);
    body.insert(
        "body".into(),
        Value::Array(
            c.elements
                .iter()
                .map(|element| {
                    if let Some(block) = &element.static_block {
                        let mut static_block = node("StaticBlock", block.loc);
                        static_block.insert(
                            "body".into(),
                            Value::Array(block.body.iter().map(stmt).collect()),
                        );
                        return Value::Object(static_block);
                    }
                    let (computed, key) =
                        prop_key(element.key.as_ref().expect("non-block class element key"));
                    let mut m = node(
                        if element.is_method {
                            "MethodDefinition"
                        } else {
                            "PropertyDefinition"
                        },
                        element.loc,
                    );
                    m.insert("key".into(), key);
                    m.insert(
                        "value".into(),
                        element.value.as_ref().map(expr).unwrap_or(Value::Null),
                    );
                    if element.is_method {
                        m.insert(
                            "kind".into(),
                            json!(if element.is_constructor {
                                "constructor"
                            } else {
                                match element.kind {
                                    PropKind::Init => "method",
                                    PropKind::Get => "get",
                                    PropKind::Set => "set",
                                }
                            }),
                        );
                    }
                    m.insert("computed".into(), json!(computed));
                    m.insert("static".into(), json!(element.is_static));
                    Value::Object(m)
                })
                .collect(),
        ),
    );
    n.insert("body".into(), Value::Object(body));
    Value::Object(n)
}

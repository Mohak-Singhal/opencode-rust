//! ESTree rendering of binding and assignment patterns.

use super::expressions::{expr, member, prop_key};
use super::{ident, node, opt};
use crate::ast::*;
use serde_json::{Value, json};

pub(super) fn pat(p: &Pat) -> Value {
    let n = match p {
        Pat::Ident(i) => return ident(i),
        Pat::Member(m) => return member(m),
        Pat::Object { properties, loc } => {
            let mut n = node("ObjectPattern", *loc);
            n.insert(
                "properties".into(),
                Value::Array(
                    properties
                        .iter()
                        .map(|p| match p {
                            ObjectPatMember::Prop(p) => {
                                let mut n = node("Property", p.loc);
                                let (computed, key) = prop_key(&p.key);
                                n.insert("method".into(), json!(false));
                                n.insert("shorthand".into(), json!(p.shorthand));
                                n.insert("computed".into(), json!(computed));
                                n.insert("key".into(), key);
                                n.insert("value".into(), pat(&p.value));
                                n.insert("kind".into(), json!("init"));
                                Value::Object(n)
                            }
                            ObjectPatMember::Rest { argument, loc } => rest(argument, *loc),
                        })
                        .collect(),
                ),
            );
            n
        }
        Pat::Array { elements, loc } => {
            let mut n = node("ArrayPattern", *loc);
            n.insert(
                "elements".into(),
                Value::Array(elements.iter().map(|e| opt(e, pat)).collect()),
            );
            n
        }
        Pat::Rest { argument, loc } => return rest(argument, *loc),
        Pat::Assign { left, right, loc } => {
            let mut n = node("AssignmentPattern", *loc);
            n.insert("left".into(), pat(left));
            n.insert("right".into(), expr(right));
            n
        }
    };
    Value::Object(n)
}

fn rest(argument: &Pat, loc: Loc) -> Value {
    let mut n = node("RestElement", loc);
    n.insert("argument".into(), pat(argument));
    Value::Object(n)
}

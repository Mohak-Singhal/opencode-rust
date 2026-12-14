//! ESTree rendering of expressions, literals, templates and object literals.

use super::functions::{class, function};
use super::patterns::pat;
use super::{ident, node, opt, private, utf16};
use crate::ast::*;
use serde_json::{Map, Value, json};

pub(super) fn lit(l: &Lit) -> Value {
    let mut n = node("Literal", l.loc);
    match &l.value {
        LitValue::Null => {
            n.insert("value".into(), Value::Null);
        }
        LitValue::Bool(b) => {
            n.insert("value".into(), json!(b));
        }
        LitValue::Number(v) => {
            n.insert(
                "value".into(),
                json!({ "f64": format!("{:016x}", v.to_bits()) }),
            );
        }
        LitValue::String(s) => {
            n.insert("value".into(), utf16(s));
        }
        LitValue::Regex { pattern, flags } => {
            n.insert(
                "regex".into(),
                json!({ "pattern": &**pattern, "flags": &**flags }),
            );
        }
        LitValue::BigInt(b) => {
            n.insert("bigint".into(), json!(&**b));
        }
    }
    Value::Object(n)
}

pub(super) fn prop_key(k: &PropKey) -> (bool, Value) {
    match k {
        PropKey::Ident(i) => (false, ident(i)),
        PropKey::Lit(l) => (false, lit(l)),
        PropKey::Computed(e) => (true, expr(e)),
        PropKey::Private(i) => (false, private(i)),
    }
}

fn template(t: &Template) -> Value {
    let mut n = node("TemplateLiteral", t.loc);
    n.insert(
        "expressions".into(),
        Value::Array(t.expressions.iter().map(expr).collect()),
    );
    n.insert(
        "quasis".into(),
        Value::Array(
            t.quasis
                .iter()
                .map(|q| {
                    let mut n = node("TemplateElement", q.loc);
                    let mut v = Map::new();
                    v.insert("raw".into(), utf16(&q.raw));
                    v.insert("cooked".into(), opt(&q.cooked, |c| utf16(c)));
                    n.insert("value".into(), Value::Object(v));
                    n.insert("tail".into(), json!(q.tail));
                    Value::Object(n)
                })
                .collect(),
        ),
    );
    Value::Object(n)
}

fn spread(argument: Value, loc: Loc) -> Value {
    let mut n = node("SpreadElement", loc);
    n.insert("argument".into(), argument);
    Value::Object(n)
}

fn args(list: &[ExprOrSpread]) -> Value {
    Value::Array(list.iter().map(expr_or_spread).collect())
}

fn expr_or_spread(e: &ExprOrSpread) -> Value {
    match e {
        ExprOrSpread::Expr(e) => expr(e),
        ExprOrSpread::Spread { argument, loc } => spread(expr(argument), *loc),
    }
}

pub(super) fn member(m: &Member) -> Value {
    let mut n = node("MemberExpression", m.loc);
    n.insert("object".into(), expr(&m.object));
    let (computed, property) = match &m.property {
        MemberProp::Ident(i) => (false, ident(i)),
        MemberProp::Private(i) => (false, private(i)),
        MemberProp::Computed(e) => (true, expr(e)),
    };
    n.insert("property".into(), property);
    n.insert("computed".into(), json!(computed));
    n.insert("optional".into(), json!(m.optional));
    Value::Object(n)
}

fn unary_op(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Minus => "-",
        UnaryOp::Plus => "+",
        UnaryOp::Not => "!",
        UnaryOp::BitNot => "~",
        UnaryOp::Typeof => "typeof",
        UnaryOp::Void => "void",
        UnaryOp::Delete => "delete",
    }
}

fn logical_op(op: LogicalOp) -> &'static str {
    match op {
        LogicalOp::And => "&&",
        LogicalOp::Or => "||",
        LogicalOp::Nullish => "??",
    }
}

fn assign_op(op: AssignOp) -> String {
    match op {
        AssignOp::Assign => "=".into(),
        AssignOp::Compound(b) => format!("{}=", b.as_str()),
        AssignOp::Logical(l) => format!("{}=", logical_op(l)),
    }
}

pub(super) fn expr(e: &Expr) -> Value {
    let n = match e {
        Expr::Ident(i) => return ident(i),
        Expr::Lit(l) => return lit(l),
        Expr::This(loc) => node("ThisExpression", *loc),
        Expr::Array { elements, loc } => {
            let mut n = node("ArrayExpression", *loc);
            n.insert(
                "elements".into(),
                Value::Array(elements.iter().map(|e| opt(e, expr_or_spread)).collect()),
            );
            n
        }
        Expr::Object { properties, loc } => object_expr(properties, *loc),
        Expr::Function(f) => return function(f),
        Expr::Class(c) => return class(c, "ClassExpression"),
        Expr::Template(t) => return template(t),
        Expr::TaggedTemplate { tag, quasi, loc } => {
            let mut n = node("TaggedTemplateExpression", *loc);
            n.insert("tag".into(), expr(tag));
            n.insert("quasi".into(), template(quasi));
            n
        }
        Expr::Member(m) => return member(m),
        Expr::Super(loc) => node("Super", *loc),
        Expr::New {
            callee,
            arguments,
            loc,
        } => {
            let mut n = node("NewExpression", *loc);
            n.insert("callee".into(), expr(callee));
            n.insert("arguments".into(), args(arguments));
            n
        }
        Expr::Call {
            callee,
            arguments,
            optional,
            loc,
        } => {
            let mut n = node("CallExpression", *loc);
            n.insert("callee".into(), expr(callee));
            n.insert("arguments".into(), args(arguments));
            n.insert("optional".into(), json!(optional));
            n
        }
        Expr::Update {
            op,
            prefix,
            argument,
            loc,
        } => update_expr(op, *prefix, argument, *loc),
        Expr::Await { argument, loc } => {
            let mut n = node("AwaitExpression", *loc);
            n.insert("argument".into(), expr(argument));
            n
        }
        Expr::Unary { op, argument, loc } => {
            let mut n = node("UnaryExpression", *loc);
            n.insert("operator".into(), json!(unary_op(*op)));
            n.insert("prefix".into(), json!(true));
            n.insert("argument".into(), expr(argument));
            n
        }
        Expr::Binary {
            op,
            left,
            right,
            loc,
        } => {
            let mut n = node("BinaryExpression", *loc);
            n.insert("left".into(), expr(left));
            n.insert("operator".into(), json!(op.as_str()));
            n.insert("right".into(), expr(right));
            n
        }
        Expr::Logical {
            op,
            left,
            right,
            loc,
        } => {
            let mut n = node("LogicalExpression", *loc);
            n.insert("left".into(), expr(left));
            n.insert("operator".into(), json!(logical_op(*op)));
            n.insert("right".into(), expr(right));
            n
        }
        Expr::Conditional {
            test,
            consequent,
            alternate,
            loc,
        } => {
            let mut n = node("ConditionalExpression", *loc);
            n.insert("test".into(), expr(test));
            n.insert("consequent".into(), expr(consequent));
            n.insert("alternate".into(), expr(alternate));
            n
        }
        Expr::Yield {
            argument,
            delegate,
            loc,
        } => {
            let mut n = node("YieldExpression", *loc);
            n.insert("delegate".into(), json!(delegate));
            n.insert("argument".into(), opt(argument, |a| expr(a)));
            n
        }
        Expr::Assign {
            op,
            left,
            right,
            loc,
        } => {
            let mut n = node("AssignmentExpression", *loc);
            n.insert("operator".into(), json!(assign_op(*op)));
            n.insert("left".into(), pat(left));
            n.insert("right".into(), expr(right));
            n
        }
        Expr::Sequence { expressions, loc } => {
            let mut n = node("SequenceExpression", *loc);
            n.insert(
                "expressions".into(),
                Value::Array(expressions.iter().map(expr).collect()),
            );
            n
        }
        Expr::Chain { expression, loc } => {
            let mut n = node("ChainExpression", *loc);
            n.insert("expression".into(), expr(expression));
            n
        }
        Expr::PrivateName(i) => return private(i),
        Expr::Import {
            source,
            options,
            loc,
        } => {
            let mut n = node("ImportExpression", *loc);
            n.insert("source".into(), expr(source));
            n.insert("options".into(), opt(options, |o| expr(o)));
            n
        }
        Expr::Unsupported { kind, loc } => node(kind, *loc),
    };
    Value::Object(n)
}

fn object_expr(properties: &[ObjectMember], loc: Loc) -> Map<String, Value> {
    let mut n = node("ObjectExpression", loc);
    n.insert(
        "properties".into(),
        Value::Array(
            properties
                .iter()
                .map(|p| match p {
                    ObjectMember::Prop(p) => {
                        let mut n = node("Property", p.loc);
                        let (computed, key) = prop_key(&p.key);
                        n.insert("method".into(), json!(p.method));
                        n.insert("shorthand".into(), json!(p.shorthand));
                        n.insert("computed".into(), json!(computed));
                        n.insert("key".into(), key);
                        n.insert("value".into(), expr(&p.value));
                        n.insert(
                            "kind".into(),
                            json!(match p.kind {
                                PropKind::Init => "init",
                                PropKind::Get => "get",
                                PropKind::Set => "set",
                            }),
                        );
                        Value::Object(n)
                    }
                    ObjectMember::Spread { argument, loc } => spread(expr(argument), *loc),
                })
                .collect(),
        ),
    );
    n
}

fn update_expr(op: &UpdateOp, prefix: bool, argument: &Expr, loc: Loc) -> Map<String, Value> {
    let mut n = node("UpdateExpression", loc);
    n.insert(
        "operator".into(),
        json!(match op {
            UpdateOp::Increment => "++",
            UpdateOp::Decrement => "--",
        }),
    );
    n.insert("prefix".into(), json!(prefix));
    n.insert("argument".into(), expr(argument));
    n
}

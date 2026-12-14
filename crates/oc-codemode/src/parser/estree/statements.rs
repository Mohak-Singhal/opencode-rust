//! ESTree rendering of statements, loops and variable declarations.

use super::expressions::expr;
use super::functions::{class, function};
use super::modules::{export_decl, import_decl};
use super::patterns::pat;
use super::{block, ident, node, opt, stmts};
use crate::ast::*;
use serde_json::{Map, Value, json};

pub(super) fn stmt(s: &Stmt) -> Value {
    let n = match s {
        Stmt::Expr {
            expr: e,
            directive,
            loc,
        } => {
            let mut n = node("ExpressionStatement", *loc);
            n.insert("expression".into(), expr(e));
            if let Some(d) = directive {
                n.insert("directive".into(), json!(&**d));
            }
            n
        }
        Stmt::Block(b) => return block(b),
        Stmt::Empty(loc) => node("EmptyStatement", *loc),
        Stmt::Return { argument, loc } => {
            let mut n = node("ReturnStatement", *loc);
            n.insert("argument".into(), opt(argument, expr));
            n
        }
        Stmt::Labeled { label, body, loc } => {
            let mut n = node("LabeledStatement", *loc);
            n.insert("body".into(), stmt(body));
            n.insert("label".into(), ident(label));
            n
        }
        Stmt::Break { label, loc } => {
            let mut n = node("BreakStatement", *loc);
            n.insert("label".into(), opt(label, ident));
            n
        }
        Stmt::Continue { label, loc } => {
            let mut n = node("ContinueStatement", *loc);
            n.insert("label".into(), opt(label, ident));
            n
        }
        Stmt::If {
            test,
            consequent,
            alternate,
            loc,
        } => {
            let mut n = node("IfStatement", *loc);
            n.insert("test".into(), expr(test));
            n.insert("consequent".into(), stmt(consequent));
            n.insert("alternate".into(), opt(alternate, |s| stmt(s)));
            n
        }
        Stmt::Switch {
            discriminant,
            cases,
            loc,
        } => switch_stmt(discriminant, cases, *loc),
        Stmt::Throw { argument, loc } => {
            let mut n = node("ThrowStatement", *loc);
            n.insert("argument".into(), expr(argument));
            n
        }
        Stmt::Try {
            block: b,
            handler,
            finalizer,
            loc,
        } => try_stmt(b, handler, finalizer, *loc),
        Stmt::While { test, body, loc } => {
            let mut n = node("WhileStatement", *loc);
            n.insert("test".into(), expr(test));
            n.insert("body".into(), stmt(body));
            n
        }
        Stmt::DoWhile { body, test, loc } => {
            let mut n = node("DoWhileStatement", *loc);
            n.insert("body".into(), stmt(body));
            n.insert("test".into(), expr(test));
            n
        }
        Stmt::For {
            init,
            test,
            update,
            body,
            loc,
        } => for_stmt(init, test, update, body, *loc),
        Stmt::ForIn {
            left,
            right,
            body,
            loc,
        } => {
            let mut n = node("ForInStatement", *loc);
            n.insert("left".into(), for_head(left));
            n.insert("right".into(), expr(right));
            n.insert("body".into(), stmt(body));
            n
        }
        Stmt::ForOf {
            left,
            right,
            body,
            is_await,
            loc,
        } => {
            let mut n = node("ForOfStatement", *loc);
            n.insert("await".into(), json!(is_await));
            n.insert("left".into(), for_head(left));
            n.insert("right".into(), expr(right));
            n.insert("body".into(), stmt(body));
            n
        }
        Stmt::FunctionDecl(f) => return function(f),
        Stmt::ClassDecl(c) => return class(c, "ClassDeclaration"),
        Stmt::VarDecl(v) => return var_decl(v),
        Stmt::Import(i) => import_decl(i),
        Stmt::Export(e) => export_decl(e),
        Stmt::Unsupported { kind, loc } => node(kind, *loc),
    };
    Value::Object(n)
}

fn switch_stmt(discriminant: &Expr, cases: &[SwitchCase], loc: Loc) -> Map<String, Value> {
    let mut n = node("SwitchStatement", loc);
    n.insert("discriminant".into(), expr(discriminant));
    n.insert(
        "cases".into(),
        Value::Array(
            cases
                .iter()
                .map(|c| {
                    let mut n = node("SwitchCase", c.loc);
                    n.insert("consequent".into(), stmts(&c.consequent));
                    n.insert("test".into(), opt(&c.test, expr));
                    Value::Object(n)
                })
                .collect(),
        ),
    );
    n
}

fn try_stmt(
    b: &Block,
    handler: &Option<CatchClause>,
    finalizer: &Option<Block>,
    loc: Loc,
) -> Map<String, Value> {
    let mut n = node("TryStatement", loc);
    n.insert("block".into(), block(b));
    n.insert(
        "handler".into(),
        opt(handler, |h| {
            let mut n = node("CatchClause", h.loc);
            n.insert("param".into(), opt(&h.param, pat));
            n.insert("body".into(), block(&h.body));
            Value::Object(n)
        }),
    );
    n.insert("finalizer".into(), opt(finalizer, block));
    n
}

fn for_stmt(
    init: &Option<ForInit>,
    test: &Option<Expr>,
    update: &Option<Expr>,
    body: &Stmt,
    loc: Loc,
) -> Map<String, Value> {
    let mut n = node("ForStatement", loc);
    n.insert(
        "init".into(),
        opt(init, |i| match i {
            ForInit::Var(v) => var_decl(v),
            ForInit::Expr(e) => expr(e),
        }),
    );
    n.insert("test".into(), opt(test, expr));
    n.insert("update".into(), opt(update, expr));
    n.insert("body".into(), stmt(body));
    n
}

fn for_head(h: &ForHead) -> Value {
    match h {
        ForHead::Var(v) => var_decl(v),
        ForHead::Pat(p) => pat(p),
    }
}

fn var_decl(v: &VarDecl) -> Value {
    let mut n = node("VariableDeclaration", v.loc);
    n.insert(
        "declarations".into(),
        Value::Array(
            v.declarations
                .iter()
                .map(|d| {
                    let mut n = node("VariableDeclarator", d.loc);
                    n.insert("id".into(), pat(&d.id));
                    n.insert("init".into(), opt(&d.init, expr));
                    Value::Object(n)
                })
                .collect(),
        ),
    );
    n.insert("kind".into(), json!(v.kind.as_str()));
    Value::Object(n)
}

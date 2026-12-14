//! Static analysis of bindings and argument usage in the AST.

use std::rc::Rc;

use crate::ast::*;

pub fn collect_pattern_names(pattern: &Pat, out: &mut Vec<Rc<str>>) {
    match pattern {
        Pat::Ident(i) => out.push(i.name.clone()),
        Pat::Assign { left, .. } => collect_pattern_names(left, out),
        Pat::Rest { argument, .. } => collect_pattern_names(argument, out),
        Pat::Array { elements, .. } => {
            for e in elements.iter().flatten() {
                collect_pattern_names(e, out);
            }
        }
        Pat::Object { properties, .. } => {
            for p in properties {
                match p {
                    ObjectPatMember::Rest { argument, .. } => collect_pattern_names(argument, out),
                    ObjectPatMember::Prop(p) => collect_pattern_names(&p.value, out),
                }
            }
        }
        Pat::Member(_) => {}
    }
}

pub(super) fn pattern_names(pattern: &Pat) -> Vec<Rc<str>> {
    let mut out = Vec::new();
    collect_pattern_names(pattern, &mut out);
    out
}

// `var` names declared anywhere in a function body except inside nested functions.
pub(super) fn collect_var_names(node: &Stmt, out: &mut Vec<Rc<str>>) {
    match node {
        Stmt::VarDecl(d) => {
            if d.kind == VarKind::Var {
                for decl in &d.declarations {
                    collect_pattern_names(&decl.id, out);
                }
            }
        }
        Stmt::Block(b) => b.body.iter().for_each(|s| collect_var_names(s, out)),
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            collect_var_names(consequent, out);
            if let Some(a) = alternate {
                collect_var_names(a, out);
            }
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init
                && d.kind == VarKind::Var
            {
                for decl in &d.declarations {
                    collect_pattern_names(&decl.id, out);
                }
            }
            collect_var_names(body, out);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForHead::Var(d) = left
                && d.kind == VarKind::Var
            {
                for decl in &d.declarations {
                    collect_pattern_names(&decl.id, out);
                }
            }
            collect_var_names(body, out);
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Labeled { body, .. } => {
            collect_var_names(body, out)
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                c.consequent.iter().for_each(|s| collect_var_names(s, out));
            }
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            block.body.iter().for_each(|s| collect_var_names(s, out));
            if let Some(h) = handler {
                h.body.body.iter().for_each(|s| collect_var_names(s, out));
            }
            if let Some(f) = finalizer {
                f.body.iter().for_each(|s| collect_var_names(s, out));
            }
        }
        _ => {}
    }
}

// Whether a function body (or a parameter default) reads `arguments`, looking through arrows but not nested
// functions, which own theirs.
pub(super) fn uses_arguments(f: &Function) -> bool {
    arguments_scan::func(f)
}

mod arguments_scan {
    use super::*;

    fn expr(e: &Expr) -> bool {
        match e {
            Expr::Ident(i) => &*i.name == "arguments",
            Expr::Lit(_)
            | Expr::This(_)
            | Expr::Super(_)
            | Expr::PrivateName(_)
            | Expr::Unsupported { .. }
            | Expr::Class(_) => false,
            Expr::Array { elements, .. } => elements.iter().flatten().any(eos),
            Expr::Object { properties, .. } => properties.iter().any(|p| match p {
                ObjectMember::Prop(p) => key(&p.key) || expr(&p.value),
                ObjectMember::Spread { argument, .. } => expr(argument),
            }),
            Expr::Function(f) => f.kind == FunctionKind::Arrow && func(f),
            Expr::Template(t) => t.expressions.iter().any(expr),
            Expr::TaggedTemplate { tag, quasi, .. } => {
                expr(tag) || quasi.expressions.iter().any(expr)
            }
            Expr::Member(m) => member(m),
            Expr::New {
                callee, arguments, ..
            } => expr(callee) || arguments.iter().any(eos),
            Expr::Call {
                callee, arguments, ..
            } => expr(callee) || arguments.iter().any(eos),
            Expr::Update { argument, .. }
            | Expr::Await { argument, .. }
            | Expr::Unary { argument, .. } => expr(argument),
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                expr(left) || expr(right)
            }
            Expr::Conditional {
                test,
                consequent,
                alternate,
                ..
            } => expr(test) || expr(consequent) || expr(alternate),
            Expr::Yield { argument, .. } => argument.as_ref().map(|a| expr(a)).unwrap_or(false),
            Expr::Assign { left, right, .. } => pat(left) || expr(right),
            Expr::Sequence { expressions, .. } => expressions.iter().any(expr),
            Expr::Chain { expression, .. } => expr(expression),
            Expr::Import {
                source, options, ..
            } => expr(source) || options.as_ref().is_some_and(|o| expr(o)),
        }
    }
    fn member(m: &Member) -> bool {
        expr(&m.object)
            || match &m.property {
                MemberProp::Ident(i) => &*i.name == "arguments",
                MemberProp::Private(_) => false,
                MemberProp::Computed(e) => expr(e),
            }
    }
    fn key(k: &PropKey2) -> bool {
        match k {
            crate::ast::PropKey::Ident(i) => &*i.name == "arguments",
            crate::ast::PropKey::Computed(e) => expr(e),
            _ => false,
        }
    }
    type PropKey2 = crate::ast::PropKey;
    fn eos(e: &ExprOrSpread) -> bool {
        match e {
            ExprOrSpread::Expr(e) => expr(e),
            ExprOrSpread::Spread { argument, .. } => expr(argument),
        }
    }
    fn pat(p: &Pat) -> bool {
        match p {
            Pat::Ident(i) => &*i.name == "arguments",
            Pat::Member(m) => member(m),
            Pat::Object { properties, .. } => properties.iter().any(|p| match p {
                ObjectPatMember::Prop(p) => key(&p.key) || pat(&p.value),
                ObjectPatMember::Rest { argument, .. } => pat(argument),
            }),
            Pat::Array { elements, .. } => elements.iter().flatten().any(pat),
            Pat::Rest { argument, .. } => pat(argument),
            Pat::Assign { left, right, .. } => pat(left) || expr(right),
        }
    }
    fn stmt(s: &Stmt) -> bool {
        match s {
            Stmt::Expr { expr: e, .. } => expr(e),
            Stmt::Block(b) => b.body.iter().any(stmt),
            Stmt::Empty(_)
            | Stmt::Break { .. }
            | Stmt::Continue { .. }
            | Stmt::Unsupported { .. } => false,
            Stmt::Return { argument, .. } => argument.as_ref().map(expr).unwrap_or(false),
            Stmt::Labeled { body, .. } => stmt(body),
            Stmt::If {
                test,
                consequent,
                alternate,
                ..
            } => {
                expr(test)
                    || stmt(consequent)
                    || alternate.as_ref().map(|a| stmt(a)).unwrap_or(false)
            }
            Stmt::Switch {
                discriminant,
                cases,
                ..
            } => {
                expr(discriminant)
                    || cases.iter().any(|c| {
                        c.test.as_ref().map(expr).unwrap_or(false) || c.consequent.iter().any(stmt)
                    })
            }
            Stmt::Throw { argument, .. } => expr(argument),
            Stmt::Try {
                block,
                handler,
                finalizer,
                ..
            } => {
                block.body.iter().any(stmt)
                    || handler
                        .as_ref()
                        .map(|h| {
                            h.param.as_ref().map(pat).unwrap_or(false)
                                || h.body.body.iter().any(stmt)
                        })
                        .unwrap_or(false)
                    || finalizer
                        .as_ref()
                        .map(|f| f.body.iter().any(stmt))
                        .unwrap_or(false)
            }
            Stmt::While { test, body, .. } | Stmt::DoWhile { test, body, .. } => {
                expr(test) || stmt(body)
            }
            Stmt::For {
                init,
                test,
                update,
                body,
                ..
            } => {
                init.as_ref()
                    .map(|i| match i {
                        ForInit::Var(d) => decl(d),
                        ForInit::Expr(e) => expr(e),
                    })
                    .unwrap_or(false)
                    || test.as_ref().map(expr).unwrap_or(false)
                    || update.as_ref().map(expr).unwrap_or(false)
                    || stmt(body)
            }
            Stmt::ForIn {
                left, right, body, ..
            }
            | Stmt::ForOf {
                left, right, body, ..
            } => {
                (match left {
                    ForHead::Var(d) => decl(d),
                    ForHead::Pat(p) => pat(p),
                }) || expr(right)
                    || stmt(body)
            }
            Stmt::FunctionDecl(_) | Stmt::ClassDecl(_) | Stmt::Import(_) | Stmt::Export(_) => false,
            Stmt::VarDecl(d) => decl(d),
        }
    }
    fn decl(d: &VarDecl) -> bool {
        d.declarations
            .iter()
            .any(|x| pat(&x.id) || x.init.as_ref().map(expr).unwrap_or(false))
    }
    pub(super) fn func(f: &Function) -> bool {
        f.params.iter().any(pat)
            || match &f.body {
                FunctionBody::Block(b) => b.body.iter().any(stmt),
                FunctionBody::Expr(e) => expr(e),
            }
    }
}

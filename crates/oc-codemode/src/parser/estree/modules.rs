//! ESTree rendering of import and export declarations.

use super::expressions::{expr, lit};
use super::statements::stmt;
use super::{ident, node, opt, utf16};
use crate::ast::*;
use serde_json::{Map, Value};

pub(super) fn import_decl(i: &ImportDecl) -> Map<String, Value> {
    let mut n = node("ImportDeclaration", i.loc);
    n.insert(
        "specifiers".into(),
        Value::Array(i.specifiers.iter().map(import_spec).collect()),
    );
    n.insert("source".into(), lit(&i.source));
    n.insert("attributes".into(), attributes(&i.attributes));
    n
}

pub(super) fn export_decl(e: &ExportDecl) -> Map<String, Value> {
    match e {
        ExportDecl::Named {
            declaration,
            specifiers,
            source,
            attributes: attrs,
            loc,
        } => {
            let mut n = node("ExportNamedDeclaration", *loc);
            n.insert("declaration".into(), opt(declaration, stmt));
            n.insert(
                "specifiers".into(),
                Value::Array(
                    specifiers
                        .iter()
                        .map(|s| {
                            let mut n = node("ExportSpecifier", s.loc);
                            n.insert("local".into(), module_name(&s.local));
                            n.insert("exported".into(), module_name(&s.exported));
                            Value::Object(n)
                        })
                        .collect(),
                ),
            );
            n.insert("source".into(), opt(source, lit));
            n.insert("attributes".into(), attributes(attrs));
            n
        }
        ExportDecl::Default { declaration, loc } => {
            let mut n = node("ExportDefaultDeclaration", *loc);
            n.insert(
                "declaration".into(),
                match declaration {
                    ExportDefault::Decl(s) => stmt(s),
                    ExportDefault::Expr(e) => expr(e),
                },
            );
            n
        }
        ExportDecl::All {
            exported,
            source,
            attributes: attrs,
            loc,
        } => {
            let mut n = node("ExportAllDeclaration", *loc);
            n.insert("exported".into(), opt(exported, module_name));
            n.insert("source".into(), lit(source));
            n.insert("attributes".into(), attributes(attrs));
            n
        }
    }
}

fn module_name(m: &ModuleName) -> Value {
    match m {
        ModuleName::Ident(i) => ident(i),
        ModuleName::Str { value, loc } => {
            let mut n = node("Literal", *loc);
            n.insert("value".into(), utf16(value));
            Value::Object(n)
        }
    }
}

fn import_spec(s: &ImportSpec) -> Value {
    let n = match s {
        ImportSpec::Default { local, loc } => {
            let mut n = node("ImportDefaultSpecifier", *loc);
            n.insert("local".into(), ident(local));
            n
        }
        ImportSpec::Namespace { local, loc } => {
            let mut n = node("ImportNamespaceSpecifier", *loc);
            n.insert("local".into(), ident(local));
            n
        }
        ImportSpec::Named {
            imported,
            local,
            loc,
        } => {
            let mut n = node("ImportSpecifier", *loc);
            n.insert("imported".into(), module_name(imported));
            n.insert("local".into(), ident(local));
            n
        }
    };
    Value::Object(n)
}

fn attributes(list: &[ImportAttr]) -> Value {
    Value::Array(
        list.iter()
            .map(|a| {
                let mut n = node("ImportAttribute", a.loc);
                n.insert("key".into(), module_name(&a.key));
                n.insert("value".into(), lit(&a.value));
                Value::Object(n)
            })
            .collect(),
    )
}

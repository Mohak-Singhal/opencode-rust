//! ESTree JSON dump of the AST, used to compare the parser against acorn (see `tests/parser_acorn.rs` and
//! `tests/fixtures/parser/gen.js`, which applies the same normalization to acorn's output).
//!
//! Every node is `{type, start, end, loc: {line, column}, ...fields}` with acorn's field names. Differences from raw
//! acorn output, mirrored by the generator: `raw` is omitted; numeric literal values are `{"f64": "<hex bits>"}`;
//! BigInt literals carry only `bigint` and regex literals only `regex`; strings holding a lone surrogate are arrays of
//! UTF-16 code units; node kinds outside the interpreter's subset (classes, `debugger`, `with`, `MetaProperty`) carry
//! only type and location.

use crate::ast::*;
use serde_json::{Map, Value, json};

mod expressions;
mod functions;
mod modules;
mod patterns;
mod statements;

use statements::stmt;

/// Converts a program to normalized ESTree JSON.
#[doc(hidden)]
pub fn to_estree(program: &Program) -> Value {
    let mut n = node("Program", program.loc);
    n.insert("body".into(), stmts(&program.body));
    n.insert("sourceType".into(), json!("script"));
    Value::Object(n)
}

fn node(ty: &str, loc: Loc) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("type".into(), json!(ty));
    m.insert("start".into(), json!(loc.start));
    m.insert("end".into(), json!(loc.end));
    m.insert(
        "loc".into(),
        json!({ "line": loc.line, "column": loc.column }),
    );
    m
}

fn utf16(s: &[u16]) -> Value {
    match String::from_utf16(s) {
        Ok(s) => Value::String(s),
        Err(_) => Value::Array(s.iter().map(|&c| json!(c)).collect()),
    }
}

fn opt<T>(v: &Option<T>, f: impl Fn(&T) -> Value) -> Value {
    v.as_ref().map(f).unwrap_or(Value::Null)
}

fn stmts(list: &[Stmt]) -> Value {
    Value::Array(list.iter().map(stmt).collect())
}

fn ident(i: &Ident) -> Value {
    let mut n = node("Identifier", i.loc);
    n.insert("name".into(), json!(&*i.name));
    Value::Object(n)
}

fn private(i: &Ident) -> Value {
    let mut n = node("PrivateIdentifier", i.loc);
    n.insert("name".into(), json!(&*i.name));
    Value::Object(n)
}

fn block(b: &Block) -> Value {
    let mut n = node("BlockStatement", b.loc);
    n.insert("body".into(), stmts(&b.body));
    Value::Object(n)
}

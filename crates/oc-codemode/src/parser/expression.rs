//! Expression parsing (acorn's `expression.js`).

use crate::ast::{
    AssignOp, BinaryOp, Expr, FunctionKind, Lit, LitValue, LogicalOp, MemberProp, Pat, PropKey,
    UnaryOp,
};

mod atoms;
mod functions;
mod identifiers;
mod objects;
mod operators;
mod subscripts;

/// Flags for [`Parser::parse_function`](super::state::Parser::parse_function) (acorn's `FUNC_*`).
pub(super) const FUNC_STATEMENT: u8 = 1;
pub(super) const FUNC_HANGING_STATEMENT: u8 = 2;
pub(super) const FUNC_NULLABLE_ID: u8 = 4;

/// The `__proto__` tracking of acorn's `propHash` (the only part used for `ecmaVersion >= 6`).
#[derive(Default)]
struct PropHash {
    proto: bool,
}

fn utf16_eq(s: &[u16], text: &str) -> bool {
    s.len() == text.len() && s.iter().zip(text.bytes()).all(|(&a, b)| a == b as u16)
}

fn binary_op(op: &str) -> BinaryOp {
    use BinaryOp::*;
    match op {
        "==" => Eq,
        "!=" => NotEq,
        "===" => StrictEq,
        "!==" => StrictNotEq,
        "<" => Lt,
        "<=" => LtEq,
        ">" => Gt,
        ">=" => GtEq,
        "<<" => Shl,
        ">>" => Shr,
        ">>>" => UShr,
        "+" => Add,
        "-" => Sub,
        "*" => Mul,
        "/" => Div,
        "%" => Mod,
        "**" => Exp,
        "|" => BitOr,
        "^" => BitXor,
        "&" => BitAnd,
        "in" => In,
        _ => InstanceOf,
    }
}

fn assign_op(op: &str) -> AssignOp {
    match op {
        "=" => AssignOp::Assign,
        "&&=" => AssignOp::Logical(LogicalOp::And),
        "||=" => AssignOp::Logical(LogicalOp::Or),
        "??=" => AssignOp::Logical(LogicalOp::Nullish),
        _ => AssignOp::Compound(binary_op(&op[..op.len() - 1])),
    }
}

fn unary_op(op: &str) -> UnaryOp {
    match op {
        "-" => UnaryOp::Minus,
        "+" => UnaryOp::Plus,
        "!" => UnaryOp::Not,
        "~" => UnaryOp::BitNot,
        "typeof" => UnaryOp::Typeof,
        "void" => UnaryOp::Void,
        _ => UnaryOp::Delete,
    }
}

fn is_arrow(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(f) if f.kind == FunctionKind::Arrow)
}

fn is_private_field_access(expr: &Expr) -> bool {
    match expr {
        Expr::Member(m) => matches!(m.property, MemberProp::Private(_)),
        Expr::Chain { expression, .. } => is_private_field_access(expression),
        _ => false,
    }
}

fn is_simple_assign_target(expr: &Expr) -> bool {
    matches!(expr, Expr::Ident(_) | Expr::Member(_))
}

/// acorn's `checkKeyName`: a non-computed key that is the identifier or string `name`.
pub(super) fn key_is(key: &PropKey, name: &str) -> bool {
    match key {
        PropKey::Ident(id) => &*id.name == name,
        PropKey::Lit(Lit {
            value: LitValue::String(s),
            ..
        }) => utf16_eq(s, name),
        _ => false,
    }
}

fn is_simple_param_list(params: &[Pat]) -> bool {
    params.iter().all(|p| matches!(p, Pat::Ident(_)))
}

//! Function, class, and function-body nodes.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    Declaration,
    Expression,
    Arrow,
}

#[derive(Debug, Clone)]
pub struct Function {
    pub kind: FunctionKind,
    pub id: Option<Ident>,
    pub params: Vec<Pat>,
    pub body: FunctionBody,
    pub is_async: bool,
    pub is_generator: bool,
    pub loc: Loc,
}

/// A class method or field. Static blocks and private elements remain unsupported by the evaluator.
#[derive(Debug, Clone)]
pub struct ClassElement {
    pub key: Option<PropKey>,
    pub value: Option<Expr>,
    pub is_static: bool,
    pub is_method: bool,
    pub is_constructor: bool,
    pub kind: PropKind,
    pub static_block: Option<Block>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct Class {
    pub id: Option<Ident>,
    pub super_class: Option<Box<Expr>>,
    pub elements: Vec<ClassElement>,
    pub body_loc: Loc,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum FunctionBody {
    Block(Block),
    /// Concise arrow body (`expression: true`).
    Expr(Box<Expr>),
}

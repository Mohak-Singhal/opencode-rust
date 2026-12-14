//! ESTree-shaped AST produced by the acorn port in [`crate::parser`].
//!
//! The shapes mirror what acorn 8.15 (`ecmaVersion: "latest"`, `sourceType: "script"`) produces. Node kinds the
//! interpreter never evaluates (classes, `import.meta`, `new.target`, ...) are kept as [`Expr::Unsupported`] /
//! [`Stmt::Unsupported`] carrying only their ESTree type name and location, because the interpreter reports them
//! lazily, when reached, as `Syntax '<Type>' is not supported`.

mod expression;
mod function;
mod module;
mod pattern;

pub use expression::*;
pub use function::*;
pub use module::*;
pub use pattern::*;

use std::rc::Rc;

/// Source location of a node's start (and its UTF-16 offsets).
///
/// `line` is 1-based and `column` is 0-based, both counted in UTF-16 code units exactly as acorn does
/// (`\r\n`, `\r`, `\n`, ` `, ` ` are line breaks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Loc {
    pub line: u32,
    pub column: u32,
    /// UTF-16 offset of the node start.
    pub start: u32,
    /// UTF-16 offset just past the node end.
    pub end: u32,
}

/// A UTF-16 string as JavaScript sees it (may hold lone surrogates, e.g. from `"\uD800"`).
pub type Utf16 = Rc<[u16]>;

#[derive(Debug, Clone)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct Ident {
    pub name: Rc<str>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    /// `ExpressionStatement`; `directive` is set for directive-prologue string statements (acorn's `directive`).
    Expr {
        expr: Expr,
        directive: Option<Rc<str>>,
        loc: Loc,
    },
    Block(Block),
    Empty(Loc),
    Return {
        argument: Option<Expr>,
        loc: Loc,
    },
    Labeled {
        label: Ident,
        body: Box<Stmt>,
        loc: Loc,
    },
    Break {
        label: Option<Ident>,
        loc: Loc,
    },
    Continue {
        label: Option<Ident>,
        loc: Loc,
    },
    If {
        test: Expr,
        consequent: Box<Stmt>,
        alternate: Option<Box<Stmt>>,
        loc: Loc,
    },
    Switch {
        discriminant: Expr,
        cases: Vec<SwitchCase>,
        loc: Loc,
    },
    Throw {
        argument: Expr,
        loc: Loc,
    },
    Try {
        block: Block,
        handler: Option<CatchClause>,
        finalizer: Option<Block>,
        loc: Loc,
    },
    While {
        test: Expr,
        body: Box<Stmt>,
        loc: Loc,
    },
    DoWhile {
        body: Box<Stmt>,
        test: Expr,
        loc: Loc,
    },
    For {
        init: Option<ForInit>,
        test: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
        loc: Loc,
    },
    ForIn {
        left: ForHead,
        right: Expr,
        body: Box<Stmt>,
        loc: Loc,
    },
    ForOf {
        left: ForHead,
        right: Expr,
        body: Box<Stmt>,
        is_await: bool,
        loc: Loc,
    },
    FunctionDecl(Rc<Function>),
    ClassDecl(Rc<Class>),
    VarDecl(VarDecl),
    /// `ImportDeclaration`: binds globals by Node module name at the top level (upstream `bindImport`).
    Import(Rc<ImportDecl>),
    /// `ExportNamedDeclaration`, `ExportDefaultDeclaration`, `ExportAllDeclaration`: a top-level export is a parse
    /// error (`parseProgram`), a nested one is unsupported syntax when reached.
    Export(Box<ExportDecl>),
    /// Any statement outside the interpreter's subset: `ClassDeclaration`, `DebuggerStatement`, `WithStatement`.
    Unsupported {
        kind: &'static str,
        loc: Loc,
    },
}

#[derive(Debug, Clone)]
pub struct Block {
    pub body: Vec<Stmt>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct SwitchCase {
    /// `None` for `default:`.
    pub test: Option<Expr>,
    pub consequent: Vec<Stmt>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct CatchClause {
    pub param: Option<Pat>,
    pub body: Block,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum ForInit {
    Var(VarDecl),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ForHead {
    Var(VarDecl),
    Pat(Pat),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    Using,
    AwaitUsing,
}

impl VarKind {
    pub fn as_str(self) -> &'static str {
        match self {
            VarKind::Var => "var",
            VarKind::Let => "let",
            VarKind::Const => "const",
            VarKind::Using => "using",
            VarKind::AwaitUsing => "await using",
        }
    }
}

#[derive(Debug, Clone)]
pub struct VarDecl {
    pub kind: VarKind,
    pub declarations: Vec<VarDeclarator>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct VarDeclarator {
    pub id: Pat,
    pub init: Option<Expr>,
    pub loc: Loc,
}

impl Stmt {
    pub fn loc(&self) -> Loc {
        match self {
            Stmt::Block(b) => b.loc,
            Stmt::Empty(loc) => *loc,
            Stmt::FunctionDecl(f) => f.loc,
            Stmt::ClassDecl(c) => c.loc,
            Stmt::VarDecl(v) => v.loc,
            Stmt::Import(i) => i.loc,
            Stmt::Export(e) => e.loc(),
            Stmt::Expr { loc, .. }
            | Stmt::Return { loc, .. }
            | Stmt::Labeled { loc, .. }
            | Stmt::Break { loc, .. }
            | Stmt::Continue { loc, .. }
            | Stmt::If { loc, .. }
            | Stmt::Switch { loc, .. }
            | Stmt::Throw { loc, .. }
            | Stmt::Try { loc, .. }
            | Stmt::While { loc, .. }
            | Stmt::DoWhile { loc, .. }
            | Stmt::For { loc, .. }
            | Stmt::ForIn { loc, .. }
            | Stmt::ForOf { loc, .. }
            | Stmt::Unsupported { loc, .. } => *loc,
        }
    }
}

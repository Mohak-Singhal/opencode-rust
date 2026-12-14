//! Expression nodes: literals, templates, properties, operators, members, and `Expr`.

use super::*;

#[derive(Debug, Clone, PartialEq)]
pub enum LitValue {
    Null,
    Bool(bool),
    Number(f64),
    String(Utf16),
    /// `/pattern/flags`; acorn already validated the pattern.
    Regex {
        pattern: Rc<str>,
        flags: Rc<str>,
    },
    /// Digits as acorn's `bigint` property (decimal string without the `n`).
    BigInt(Rc<str>),
}

#[derive(Debug, Clone)]
pub struct Lit {
    pub value: LitValue,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct TemplateElement {
    /// `None` when the escape sequence is invalid (only possible in tagged templates).
    pub cooked: Option<Utf16>,
    pub raw: Utf16,
    pub tail: bool,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub struct Template {
    pub quasis: Vec<TemplateElement>,
    pub expressions: Vec<Expr>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum ExprOrSpread {
    Expr(Expr),
    Spread { argument: Expr, loc: Loc },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropKind {
    Init,
    Get,
    Set,
}

#[derive(Debug, Clone)]
pub enum PropKey {
    Ident(Ident),
    Lit(Lit),
    /// `[expr]` (`computed: true`).
    Computed(Box<Expr>),
    /// `#name` (only reachable in class bodies, kept for completeness).
    Private(Ident),
}

impl PropKey {
    pub fn loc(&self) -> Loc {
        match self {
            PropKey::Ident(i) | PropKey::Private(i) => i.loc,
            PropKey::Lit(l) => l.loc,
            PropKey::Computed(e) => e.loc(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Property {
    pub key: PropKey,
    pub value: Expr,
    pub kind: PropKind,
    pub method: bool,
    pub shorthand: bool,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum ObjectMember {
    Prop(Property),
    Spread { argument: Expr, loc: Loc },
}

#[derive(Debug, Clone)]
pub enum MemberProp {
    /// `a.b`
    Ident(Ident),
    /// `a.#b`
    Private(Ident),
    /// `a[expr]`
    Computed(Box<Expr>),
}

#[derive(Debug, Clone)]
pub struct Member {
    pub object: Box<Expr>,
    pub property: MemberProp,
    pub optional: bool,
    pub loc: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Minus,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Shl,
    Shr,
    UShr,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    BitOr,
    BitXor,
    BitAnd,
    In,
    InstanceOf,
}

impl BinaryOp {
    pub fn as_str(self) -> &'static str {
        use BinaryOp::*;
        match self {
            Eq => "==",
            NotEq => "!=",
            StrictEq => "===",
            StrictNotEq => "!==",
            Lt => "<",
            LtEq => "<=",
            Gt => ">",
            GtEq => ">=",
            Shl => "<<",
            Shr => ">>",
            UShr => ">>>",
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Mod => "%",
            Exp => "**",
            BitOr => "|",
            BitXor => "^",
            BitAnd => "&",
            In => "in",
            InstanceOf => "instanceof",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    /// Compound arithmetic/bitwise assignment (`+=` ... `>>>=`), holding the binary operator it applies.
    Compound(BinaryOp),
    /// `&&=`, `||=`, `??=`
    Logical(LogicalOp),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Increment,
    Decrement,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Ident(Ident),
    Lit(Lit),
    This(Loc),
    Array {
        elements: Vec<Option<ExprOrSpread>>,
        loc: Loc,
    },
    Object {
        properties: Vec<ObjectMember>,
        loc: Loc,
    },
    /// `FunctionExpression` or `ArrowFunctionExpression` (see [`Function::kind`]).
    Function(Rc<Function>),
    Class(Rc<Class>),
    Template(Template),
    TaggedTemplate {
        tag: Box<Expr>,
        quasi: Template,
        loc: Loc,
    },
    Member(Member),
    /// `super` used as a callee or member object.
    Super(Loc),
    New {
        callee: Box<Expr>,
        arguments: Vec<ExprOrSpread>,
        loc: Loc,
    },
    Call {
        callee: Box<Expr>,
        arguments: Vec<ExprOrSpread>,
        optional: bool,
        loc: Loc,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        argument: Box<Expr>,
        loc: Loc,
    },
    Await {
        argument: Box<Expr>,
        loc: Loc,
    },
    Unary {
        op: UnaryOp,
        argument: Box<Expr>,
        loc: Loc,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
        loc: Loc,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
        loc: Loc,
    },
    Conditional {
        test: Box<Expr>,
        consequent: Box<Expr>,
        alternate: Box<Expr>,
        loc: Loc,
    },
    Yield {
        argument: Option<Box<Expr>>,
        delegate: bool,
        loc: Loc,
    },
    Assign {
        op: AssignOp,
        left: Box<Pat>,
        right: Box<Expr>,
        loc: Loc,
    },
    Sequence {
        expressions: Vec<Expr>,
        loc: Loc,
    },
    Chain {
        expression: Box<Expr>,
        loc: Loc,
    },
    /// `#x` as the left operand of `#x in obj`.
    PrivateName(Ident),
    /// `import(source[, options])`: a promise of the module namespace.
    Import {
        source: Box<Expr>,
        options: Option<Box<Expr>>,
        loc: Loc,
    },
    /// Expression node types outside the subset: `ClassExpression`, `MetaProperty`.
    Unsupported {
        kind: &'static str,
        loc: Loc,
    },
}

impl Expr {
    pub fn loc(&self) -> Loc {
        match self {
            Expr::Ident(i) | Expr::PrivateName(i) => i.loc,
            Expr::Lit(l) => l.loc,
            Expr::This(loc) | Expr::Super(loc) => *loc,
            Expr::Function(f) => f.loc,
            Expr::Class(c) => c.loc,
            Expr::Template(t) => t.loc,
            Expr::Member(m) => m.loc,
            Expr::Array { loc, .. }
            | Expr::Object { loc, .. }
            | Expr::TaggedTemplate { loc, .. }
            | Expr::New { loc, .. }
            | Expr::Call { loc, .. }
            | Expr::Update { loc, .. }
            | Expr::Await { loc, .. }
            | Expr::Unary { loc, .. }
            | Expr::Binary { loc, .. }
            | Expr::Logical { loc, .. }
            | Expr::Conditional { loc, .. }
            | Expr::Yield { loc, .. }
            | Expr::Assign { loc, .. }
            | Expr::Sequence { loc, .. }
            | Expr::Chain { loc, .. }
            | Expr::Import { loc, .. }
            | Expr::Unsupported { loc, .. } => *loc,
        }
    }

    /// The ESTree `type` of this node.
    pub fn type_name(&self) -> &'static str {
        match self {
            Expr::Ident(_) => "Identifier",
            Expr::Lit(_) => "Literal",
            Expr::This(_) => "ThisExpression",
            Expr::Array { .. } => "ArrayExpression",
            Expr::Object { .. } => "ObjectExpression",
            Expr::Function(f) => match f.kind {
                FunctionKind::Arrow => "ArrowFunctionExpression",
                FunctionKind::Declaration => "FunctionDeclaration",
                FunctionKind::Expression => "FunctionExpression",
            },
            Expr::Class(_) => "ClassExpression",
            Expr::Template(_) => "TemplateLiteral",
            Expr::TaggedTemplate { .. } => "TaggedTemplateExpression",
            Expr::Member(_) => "MemberExpression",
            Expr::Super(_) => "Super",
            Expr::New { .. } => "NewExpression",
            Expr::Call { .. } => "CallExpression",
            Expr::Update { .. } => "UpdateExpression",
            Expr::Await { .. } => "AwaitExpression",
            Expr::Unary { .. } => "UnaryExpression",
            Expr::Binary { .. } => "BinaryExpression",
            Expr::Logical { .. } => "LogicalExpression",
            Expr::Conditional { .. } => "ConditionalExpression",
            Expr::Yield { .. } => "YieldExpression",
            Expr::Assign { .. } => "AssignmentExpression",
            Expr::Sequence { .. } => "SequenceExpression",
            Expr::Chain { .. } => "ChainExpression",
            Expr::PrivateName(_) => "PrivateIdentifier",
            Expr::Import { .. } => "ImportExpression",
            Expr::Unsupported { kind, .. } => kind,
        }
    }
}

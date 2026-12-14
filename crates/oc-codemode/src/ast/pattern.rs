//! Binding and assignment pattern nodes.

use super::*;

#[derive(Debug, Clone)]
pub struct ObjectPatProp {
    pub key: PropKey,
    pub value: Pat,
    pub shorthand: bool,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum ObjectPatMember {
    Prop(ObjectPatProp),
    Rest { argument: Box<Pat>, loc: Loc },
}

/// Binding and assignment targets (ESTree `Pattern`, plus `MemberExpression` in assignment position).
#[derive(Debug, Clone)]
pub enum Pat {
    Ident(Ident),
    Member(Member),
    Object {
        properties: Vec<ObjectPatMember>,
        loc: Loc,
    },
    Array {
        elements: Vec<Option<Pat>>,
        loc: Loc,
    },
    Rest {
        argument: Box<Pat>,
        loc: Loc,
    },
    Assign {
        left: Box<Pat>,
        right: Box<Expr>,
        loc: Loc,
    },
}

impl Pat {
    pub fn loc(&self) -> Loc {
        match self {
            Pat::Ident(i) => i.loc,
            Pat::Member(m) => m.loc,
            Pat::Object { loc, .. }
            | Pat::Array { loc, .. }
            | Pat::Rest { loc, .. }
            | Pat::Assign { loc, .. } => *loc,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Pat::Ident(_) => "Identifier",
            Pat::Member(_) => "MemberExpression",
            Pat::Object { .. } => "ObjectPattern",
            Pat::Array { .. } => "ArrayPattern",
            Pat::Rest { .. } => "RestElement",
            Pat::Assign { .. } => "AssignmentPattern",
        }
    }
}

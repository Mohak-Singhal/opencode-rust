//! Math spacing around binary and relational symbol roles.

use crate::merman::math::types::*;

pub(super) fn node_role(node: &MathNode) -> Option<SymbolRole> {
    match node {
        MathNode::Symbol { role, .. } => *role,
        MathNode::Operator { .. } => Some(SymbolRole::Operator),
        MathNode::Fraction { .. } | MathNode::Root { .. } | MathNode::Matrix { .. } => {
            Some(SymbolRole::Operator)
        }
        MathNode::Scripts { base, .. } => node_role(base),
        _ => None,
    }
}
pub(super) fn needs_math_space(
    previous: Option<SymbolRole>,
    current: Option<SymbolRole>,
    count: usize,
) -> bool {
    if count == 0 {
        return false;
    }
    if previous == Some(SymbolRole::Punctuation)
        || previous == Some(SymbolRole::Opening)
        || current == Some(SymbolRole::Punctuation)
        || current == Some(SymbolRole::Closing)
    {
        return false;
    }
    matches!(
        previous,
        Some(SymbolRole::Binary) | Some(SymbolRole::Relation) | Some(SymbolRole::Operator)
    ) || matches!(
        current,
        Some(SymbolRole::Binary) | Some(SymbolRole::Relation) | Some(SymbolRole::Operator)
    )
}
pub(super) fn normalize_binary_role(
    role: Option<SymbolRole>,
    previous: Option<SymbolRole>,
    next: Option<SymbolRole>,
) -> Option<SymbolRole> {
    if role != Some(SymbolRole::Binary) {
        return role;
    }
    if previous.is_none()
        || matches!(
            previous,
            Some(SymbolRole::Binary)
                | Some(SymbolRole::Relation)
                | Some(SymbolRole::Operator)
                | Some(SymbolRole::Punctuation)
                | Some(SymbolRole::Opening)
        )
        || next.is_none()
        || matches!(
            next,
            Some(SymbolRole::Binary)
                | Some(SymbolRole::Relation)
                | Some(SymbolRole::Punctuation)
                | Some(SymbolRole::Closing)
        )
    {
        return Some(SymbolRole::Ordinary);
    }
    role
}
pub(super) fn next_significant_role(nodes: &[MathNode], start: usize) -> Option<SymbolRole> {
    for node in nodes.iter().skip(start) {
        if matches!(node, MathNode::Space(_)) {
            continue;
        }
        return Some(node_role(node).unwrap_or(SymbolRole::Ordinary));
    }
    None
}

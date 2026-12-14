//! Lookup tables for environments, big operators, spacing, symbols, delimiters, and symbol roles.

use crate::merman::math::symbols::{
    ARROWS_TABLE, BINARY_TABLE, DELIMITERTABLE_TABLE, ORDINARY_TABLE, PUNCTUATION_TABLE,
    RELATION_TABLE, SPACING_COMMANDS,
};
use crate::merman::math::types::{MatrixEnvironment, SymbolRole};

pub(super) fn env_name(e: MatrixEnvironment) -> &'static str {
    match e {
        MatrixEnvironment::Matrix => "matrix",
        MatrixEnvironment::Pmatrix => "pmatrix",
        MatrixEnvironment::Bmatrix => "bmatrix",
        MatrixEnvironment::BMatrixCap => "Bmatrix",
        MatrixEnvironment::Vmatrix => "vmatrix",
        MatrixEnvironment::VMatrixCap => "Vmatrix",
        MatrixEnvironment::Cases => "cases",
        MatrixEnvironment::Aligned => "aligned",
        MatrixEnvironment::Align => "align",
        MatrixEnvironment::Gathered => "gathered",
        MatrixEnvironment::Gather => "gather",
        MatrixEnvironment::Smallmatrix => "smallmatrix",
        MatrixEnvironment::Array => "array",
    }
}

pub(super) fn is_big_command(cmd: &str) -> bool {
    // /^(?:big|Big|bigg|Bigg)[lrm]?$/ — longest-prefix match matters ("bigg" vs "big").
    for b in ["bigg", "Bigg", "big", "Big"] {
        if let Some(rest) = cmd.strip_prefix(b) {
            return rest.is_empty() || (rest.len() == 1 && matches!(rest, "l" | "r" | "m"));
        }
    }
    false
}

pub(super) fn spacing_width(cmd: &str) -> Option<i32> {
    SPACING_COMMANDS
        .iter()
        .find(|(k, _)| *k == cmd)
        .map(|(_, v)| *v)
}
pub(super) fn symbol_lookup(cmd: &str) -> Option<(&'static str, Option<SymbolRole>)> {
    for (tab, role) in [
        (ORDINARY_TABLE.as_slice(), SymbolRole::Ordinary),
        (BINARY_TABLE.as_slice(), SymbolRole::Binary),
        (RELATION_TABLE.as_slice(), SymbolRole::Relation),
        (ARROWS_TABLE.as_slice(), SymbolRole::Relation),
        (PUNCTUATION_TABLE.as_slice(), SymbolRole::Punctuation),
    ] {
        if let Some((_, v)) = tab.iter().find(|(k, _)| *k == cmd) {
            return Some((v, Some(role)));
        }
    }
    None
}
pub(super) fn delimiter_lookup(key: &str) -> Option<&'static str> {
    DELIMITERTABLE_TABLE
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
}

pub(super) fn infer_role(c: char) -> SymbolRole {
    if "+-*/×÷±∓".contains(c) {
        SymbolRole::Binary
    } else if "=<>≤≥≠≈∈∉⊂⊃".contains(c) {
        SymbolRole::Relation
    } else if ",;:".contains(c) {
        SymbolRole::Punctuation
    } else if "([{".contains(c) {
        SymbolRole::Opening
    } else if ")]}".contains(c) {
        SymbolRole::Closing
    } else {
        SymbolRole::Ordinary
    }
}

pub(super) fn negate_symbol(value: &str) -> String {
    match value {
        "=" => "≠".into(),
        "∈" => "∉".into(),
        "∋" => "∌".into(),
        "≡" => "≢".into(),
        "≈" => "≉".into(),
        "∼" => "≁".into(),
        "<" => "≮".into(),
        ">" => "≯".into(),
        "≤" => "≰".into(),
        "≥" => "≱".into(),
        "⊂" => "⊄".into(),
        "⊃" => "⊅".into(),
        "⊆" => "⊈".into(),
        "⊇" => "⊉".into(),
        "∣" => "∤".into(),
        "∥" => "∦".into(),
        _ => format!("{value}\u{338}"),
    }
}

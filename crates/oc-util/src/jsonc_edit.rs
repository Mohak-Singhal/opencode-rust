//! Faithful port of the parts of `jsonc-parser` 3.3.1 that opencode uses for
//! comment-preserving JSONC edits: the scanner (`createScanner`), the tolerant
//! tree parser (`parseTree`, `findNodeAtLocation`, `getNodeValue`), the
//! value parser (`parse`), the range formatter (`format`) and the property
//! editor (`modify` = `setProperty` + `withFormatting`, `applyEdits`).
//!
//! Offsets are **byte** offsets into the UTF-8 text (upstream uses UTF-16 code
//! unit offsets); every offset produced lands on a token boundary, which is
//! always a char boundary, so the resulting text is identical to upstream.

mod edit;
mod format;
mod parser;
mod scanner;
mod tree;

pub use edit::{
    InsertionIndexFn, ModifyOptions, apply_edit, apply_edits, apply_modify, modify, remove_property,
};
pub use format::{Edit, FormattingOptions, Range, format};
pub use parser::{ParseError, ParseErrorCode, ParseOptions, parse};
pub use scanner::{ScanError, Scanner, SyntaxKind, create_scanner};
pub use tree::{
    Node, NodeId, NodeType, Segment, Tree, find_node_at_location, get_node_path, get_node_value,
    parse_tree, parse_tree_with,
};

#[cfg(test)]
mod tests;

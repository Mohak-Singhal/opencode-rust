//! Flowchart node-token and edge-operator parsing (split from `parser`
//! for size): shape detection, subgraph tokens, and edge operators.

use std::collections::{HashMap, HashSet};

use fancy_regex::Regex as FancyRegex;

use super::super::types::{
    FlowchartEdge, FlowchartEdgeStyle, FlowchartNode, FlowchartNodeShape, FlowchartSubgraph,
};
use super::{ID_PATTERN, cap, edge_op_re, is_id_only, strip_class_semi};
use crate::merman::core::mermaid::strip_mermaid_quotes;

pub(super) fn node_re(p: &str) -> FancyRegex {
    FancyRegex::new(&format!("^{p}$")).expect("constant regex pattern is valid")
}
pub(super) fn shape_checks() -> Vec<(FancyRegex, FlowchartNodeShape)> {
    vec![
        (
            node_re(&format!(r"({ID_PATTERN})\[\((.+)\)\]")),
            FlowchartNodeShape::Database,
        ),
        (
            node_re(&format!(r"({ID_PATTERN})\[\[(.+)\]\]")),
            FlowchartNodeShape::Subroutine,
        ),
        (
            node_re(&format!(r"({ID_PATTERN})\(\[(.+)\]\)")),
            FlowchartNodeShape::Rounded,
        ),
        (
            node_re(&format!(r"({ID_PATTERN})\((.+)\)")),
            FlowchartNodeShape::Rounded,
        ),
        (
            node_re(&format!(r"({ID_PATTERN})\{{(.+)\}}")),
            FlowchartNodeShape::Decision,
        ),
        (
            node_re(&format!(r"({ID_PATTERN})\[(.+)\]")),
            FlowchartNodeShape::Box,
        ),
    ]
}

pub(super) fn parse_node_token(token: &str) -> FlowchartNode {
    let trimmed = token.trim().strip_suffix(';').unwrap_or(token.trim());
    for (re, shape) in shape_checks() {
        if let Ok(Some(c)) = re.captures(trimmed) {
            return FlowchartNode {
                id: cap(&c, 1)
                    .expect("capture group is mandatory in the pattern")
                    .into(),
                label: strip_mermaid_quotes(
                    cap(&c, 2).expect("capture group is mandatory in the pattern"),
                ),
                shape,
            };
        }
    }
    FlowchartNode {
        id: trimmed.into(),
        label: trimmed.into(),
        shape: FlowchartNodeShape::Box,
    }
}

pub(super) fn strip_node_token(token: &str) -> String {
    strip_class_semi(token).trim().to_string()
}

pub(super) fn is_supported_node_token(token: &str) -> bool {
    let t = strip_node_token(token);
    if FancyRegex::new(&format!("^{ID_PATTERN}\\(\\(.+\\)\\)$"))
        .expect("constant regex pattern is valid")
        .is_match(&t)
        .unwrap_or(false)
    {
        return false;
    }
    if is_id_only(&t) {
        return true;
    }
    shape_checks()
        .iter()
        .any(|(re, _)| re.is_match(&t).unwrap_or(false))
}
pub(super) fn has_explicit_shape(token: &str) -> bool {
    FancyRegex::new(&format!("^{ID_PATTERN}(?:\\[|\\(|\\{{)"))
        .expect("constant regex pattern is valid")
        .is_match(token.trim())
        .unwrap_or(false)
}

pub(super) fn ensure_node(
    nodes: &mut indexmap::IndexMap<String, FlowchartNode>,
    token: &str,
) -> String {
    let node = parse_node_token(token);
    let id = node.id.clone();
    match nodes.get_mut(&id) {
        None => {
            nodes.insert(id.clone(), node);
        }
        Some(e) => {
            if has_explicit_shape(token) {
                e.label = node.label;
                e.shape = node.shape;
            }
        }
    }
    id
}
pub(super) fn add_to_subgraph(sgs: &mut [FlowchartSubgraph], cur: Option<usize>, id: &str) {
    if let Some(i) = cur
        && !sgs[i].node_ids.iter().any(|n| n == id)
    {
        sgs[i].node_ids.push(id.into());
    }
}

pub(super) fn split_node_group(token: &str) -> Vec<String> {
    let mut groups = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut quoted = false;
    let mut start = 0usize;
    let chars: Vec<(usize, char)> = token.char_indices().collect();
    for pos in 0..chars.len() {
        let (bi, ch) = chars[pos];
        if quoted {
            let prev = if pos > 0 {
                Some(chars[pos - 1].1)
            } else {
                None
            };
            if ch == '"' && prev != Some('\\') {
                quoted = false;
            }
            continue;
        }
        if ch == '"' {
            quoted = true;
            continue;
        }
        if matches!(ch, '[' | '(' | '{') {
            stack.push(ch);
            continue;
        }
        if let Some(&top) = stack.last() {
            let exp = match top {
                '[' => ']',
                '(' => ')',
                _ => '}',
            };
            if ch == exp {
                stack.pop();
                continue;
            }
        }
        if stack.is_empty() && ch == '&' {
            groups.push(token[start..bi].into());
            start = bi + ch.len_utf8();
        }
    }
    groups.push(token[start..].into());
    groups
}

pub(super) fn edge_style(arrows: &[&str]) -> Option<FlowchartEdgeStyle> {
    if arrows.iter().any(|a| a.contains("==")) {
        return Some(FlowchartEdgeStyle::Thick);
    }
    if arrows.iter().any(|a| a.contains('.')) {
        return Some(FlowchartEdgeStyle::Dashed);
    }
    None
}

pub(super) struct ParsedEdgeOperator {
    pub(super) index: usize,
    pub(super) end: usize,
    pub(super) label: String,
    pub(super) style: Option<FlowchartEdgeStyle>,
    pub(super) arrowhead: bool,
    pub(super) source_arrowhead: bool,
    pub(super) order_only: bool,
}

pub(super) fn parse_edge_operators(line: &str) -> Vec<ParsedEdgeOperator> {
    let masked = mask_node_label_operators(line);
    let mut out = Vec::new();
    for res in edge_op_re().captures_iter(&masked) {
        let Ok(c) = res else { continue };
        let whole = c.get(0).expect("capture group is mandatory in the pattern");
        let inline = cap(&c, 1);
        let start = inline
            .or_else(|| cap(&c, 3))
            .or_else(|| cap(&c, 6))
            .unwrap_or("");
        let end = inline
            .or_else(|| cap(&c, 5))
            .or_else(|| cap(&c, 6))
            .unwrap_or("");
        let lg = if cap(&c, 2).is_some() {
            Some(2)
        } else if cap(&c, 4).is_some() {
            Some(4)
        } else if cap(&c, 7).is_some() {
            Some(7)
        } else {
            None
        };
        let label = match lg {
            Some(g) => {
                let m = c.get(g).expect("group was checked by cap() above");
                strip_mermaid_quotes(&line[m.start()..m.end()])
            }
            None => strip_mermaid_quotes(""),
        };
        out.push(ParsedEdgeOperator {
            index: whole.start(),
            end: whole.end(),
            label,
            style: edge_style(&[start, end]),
            arrowhead: end == "~~~" || end.ends_with('>'),
            source_arrowhead: start.starts_with('<'),
            order_only: end == "~~~",
        });
    }
    out
}

pub(super) fn mask_node_label_operators(line: &str) -> String {
    let mut chars: Vec<char> = line.chars().collect();
    let mut stack: Vec<char> = Vec::new();
    let mut quoted = false;
    for i in 0..chars.len() {
        let ch = chars[i];
        if quoted {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            if ch == '"' && prev != Some('\\') {
                quoted = false;
            } else if matches!(ch, '<' | '>' | '=' | '.' | '-') {
                chars[i] = ' ';
            }
            continue;
        }
        if ch == '"' {
            quoted = true;
            continue;
        }
        if matches!(ch, '[' | '(' | '{') {
            stack.push(ch);
            continue;
        }
        if let Some(&top) = stack.last() {
            let exp = match top {
                '[' => ']',
                '(' => ')',
                _ => '}',
            };
            if ch == exp {
                stack.pop();
                continue;
            }
        }
        if !stack.is_empty() && matches!(ch, '<' | '>' | '=' | '.' | '-') {
            chars[i] = ' ';
        }
    }
    chars.into_iter().collect()
}

pub(super) fn has_internal_separator(line: &str) -> bool {
    let mut stack: Vec<char> = Vec::new();
    let mut quoted = false;
    let mut edge_label = false;
    let chars: Vec<char> = line.chars().collect();
    let final_index = line.trim_end().chars().count().saturating_sub(1);
    for (i, &ch) in chars.iter().enumerate() {
        if quoted {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            if ch == '"' && prev != Some('\\') {
                quoted = false;
            }
            continue;
        }
        if ch == '"' {
            quoted = true;
            continue;
        }
        if matches!(ch, '[' | '(' | '{') {
            stack.push(ch);
            continue;
        }
        if let Some(&top) = stack.last() {
            let exp = match top {
                '[' => ']',
                '(' => ')',
                _ => '}',
            };
            if ch == exp {
                stack.pop();
                continue;
            }
        }
        if stack.is_empty() && ch == '|' {
            edge_label = !edge_label;
            continue;
        }
        if ch == ';' && i < final_index && stack.is_empty() && !edge_label {
            return true;
        }
    }
    false
}

pub(super) fn collect_descendants(sgs: &[FlowchartSubgraph], id: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    for child in sgs {
        if child.parent_id.as_deref() != Some(id) {
            continue;
        }
        ids.insert(child.id.clone());
        ids.extend(collect_descendants(sgs, &child.id.clone()));
    }
    ids
}

pub(super) fn resolve_subgraph_endpoints(
    nodes: &mut indexmap::IndexMap<String, FlowchartNode>,
    edges: &[FlowchartEdge],
    sgs: &mut [FlowchartSubgraph],
    explicit: &HashSet<String>,
    referenced: &HashMap<String, HashSet<String>>,
) {
    let mut resolved: HashSet<String> = HashSet::new();
    for si in (0..sgs.len()).rev() {
        let sid = sgs[si].id.clone();
        sgs[si].node_ids.retain(|id| !resolved.contains(id));
        let descendants = collect_descendants(sgs, &sid);
        let mut members: HashSet<String> = HashSet::new();
        for cand in sgs.iter() {
            if cand.id != sid && !descendants.contains(&cand.id) {
                continue;
            }
            for nid in &cand.node_ids {
                if nid != &sid && !descendants.contains(nid) && !resolved.contains(nid) {
                    members.insert(nid.clone());
                }
            }
        }
        let links = edges.iter().any(|e| {
            (e.from == sid
                && (e.to == sid || members.contains(&e.to) || descendants.contains(&e.to)))
                || (e.to == sid && (members.contains(&e.from) || descendants.contains(&e.from)))
        });
        if explicit.contains(&sid)
            || referenced.get(&sid).is_some_and(|s| s.contains(&sid))
            || members.is_empty()
            || links
        {
            continue;
        }
        resolved.insert(sid.clone());
        nodes.shift_remove(&sid);
    }
    for sg in sgs.iter_mut() {
        sg.node_ids.retain(|id| !resolved.contains(id));
    }
}

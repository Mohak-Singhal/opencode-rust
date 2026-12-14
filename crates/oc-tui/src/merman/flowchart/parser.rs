//! Port of upstream `flowchart/parser.ts`.
use super::types::{
    FlowchartDiagram, FlowchartDirection, FlowchartEdge, FlowchartEdgeStyle, FlowchartNode,
    FlowchartNodeShape, FlowchartSubgraph,
};
use crate::merman::core::mermaid::{
    first_meaningful_mermaid_line, meaningful_numbered_mermaid_lines, strip_mermaid_quotes,
};
use crate::merman::diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
use fancy_regex::Regex as FancyRegex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const DEFAULT_DIRECTION: FlowchartDirection = FlowchartDirection::Td;
const ID_PATTERN: &str = "[A-Za-z_][A-Za-z0-9_.-]*";
const MAX_FLOWCHART_LINE_LENGTH: usize = 10_000;
const EDGE_OPERATOR_PATTERN: &str = r"(-\.(?!->)(.+?)\.(?:->|-))|(?<![-=.])(--|==|-\.)(?![-.=>])\s*(.+?)\s*(-->|==>|\.->|-\.->|\.-)|(<-->|-->|==>|-\.->|---|~~~)\s*(?:\|([^|]*)\|\s*)?";

fn header_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^(flowchart|graph)(?:\s+(TB|TD|BT|LR|RL))?$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn subgraph_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^subgraph\s+(.+)$").expect("constant regex pattern is valid")
    });
    &R
}
fn subgraph_direction_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^direction\s+(TB|TD|BT|LR|RL)$")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn ignored_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(r"(?i)^(classDef|class|style|linkStyle)\b")
            .expect("constant regex pattern is valid")
    });
    &R
}
fn edge_op_re() -> &'static FancyRegex {
    static R: LazyLock<FancyRegex> = LazyLock::new(|| {
        FancyRegex::new(EDGE_OPERATOR_PATTERN).expect("constant regex pattern is valid")
    });
    &R
}

fn cap<'a>(c: &fancy_regex::Captures<'a>, i: usize) -> Option<&'a str> {
    c.get(i).map(|m| m.as_str())
}
fn normalize_direction(v: Option<&str>) -> FlowchartDirection {
    v.and_then(FlowchartDirection::from_str_upper)
        .unwrap_or(DEFAULT_DIRECTION)
}
fn is_id_only(v: &str) -> bool {
    FancyRegex::new(&format!("^{ID_PATTERN}$"))
        .expect("constant regex pattern is valid")
        .is_match(v)
        .unwrap_or(false)
}
fn normalize_subgraph_id(v: &str, idx: usize) -> String {
    let s = strip_mermaid_quotes(v);
    if is_id_only(&s) {
        s
    } else {
        format!("subgraph_{}", idx + 1)
    }
}

fn strip_class_semi(token: &str) -> String {
    let mut out = token.to_string();
    if let Some(start) = out.find(":::") {
        let bytes = out.as_bytes();
        let mut ms = start;
        while ms > 0 && bytes[ms - 1].is_ascii_whitespace() {
            ms -= 1;
        }
        out.truncate(ms);
    }
    if let Some(s) = out.strip_suffix(';') {
        out = s.to_string();
    }
    out
}

fn parse_subgraph_token(token: &str, idx: usize) -> (String, String) {
    let trimmed = strip_class_semi(token.trim());
    let re = FancyRegex::new(&format!(r"^({ID_PATTERN})\s*\[(.+)\]$"))
        .expect("constant regex pattern is valid");
    if let Ok(Some(c)) = re.captures(&trimmed) {
        return (
            cap(&c, 1)
                .expect("capture group is mandatory in the pattern")
                .into(),
            strip_mermaid_quotes(cap(&c, 2).expect("capture group is mandatory in the pattern")),
        );
    }
    (
        normalize_subgraph_id(&trimmed, idx),
        strip_mermaid_quotes(&trimmed),
    )
}

fn node_re(p: &str) -> FancyRegex {
    FancyRegex::new(&format!("^{p}$")).expect("constant regex pattern is valid")
}
fn shape_checks() -> Vec<(FancyRegex, FlowchartNodeShape)> {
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

fn parse_node_token(token: &str) -> FlowchartNode {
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

fn strip_node_token(token: &str) -> String {
    strip_class_semi(token).trim().to_string()
}

fn is_supported_node_token(token: &str) -> bool {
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
fn has_explicit_shape(token: &str) -> bool {
    FancyRegex::new(&format!("^{ID_PATTERN}(?:\\[|\\(|\\{{)"))
        .expect("constant regex pattern is valid")
        .is_match(token.trim())
        .unwrap_or(false)
}

fn ensure_node(nodes: &mut indexmap::IndexMap<String, FlowchartNode>, token: &str) -> String {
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
fn add_to_subgraph(sgs: &mut [FlowchartSubgraph], cur: Option<usize>, id: &str) {
    if let Some(i) = cur
        && !sgs[i].node_ids.iter().any(|n| n == id)
    {
        sgs[i].node_ids.push(id.into());
    }
}

fn split_node_group(token: &str) -> Vec<String> {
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

fn edge_style(arrows: &[&str]) -> Option<FlowchartEdgeStyle> {
    if arrows.iter().any(|a| a.contains("==")) {
        return Some(FlowchartEdgeStyle::Thick);
    }
    if arrows.iter().any(|a| a.contains('.')) {
        return Some(FlowchartEdgeStyle::Dashed);
    }
    None
}

struct ParsedEdgeOperator {
    index: usize,
    end: usize,
    label: String,
    style: Option<FlowchartEdgeStyle>,
    arrowhead: bool,
    source_arrowhead: bool,
    order_only: bool,
}

fn parse_edge_operators(line: &str) -> Vec<ParsedEdgeOperator> {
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

fn mask_node_label_operators(line: &str) -> String {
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

fn has_internal_separator(line: &str) -> bool {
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

fn collect_descendants(sgs: &[FlowchartSubgraph], id: &str) -> HashSet<String> {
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

fn resolve_subgraph_endpoints(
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

pub fn is_mermaid_flowchart_diagram(content: &str) -> bool {
    header_re()
        .is_match(&first_meaningful_mermaid_line(content).unwrap_or_default())
        .unwrap_or(false)
}

pub fn parse_mermaid_flowchart_diagram(
    content: &str,
) -> Result<FlowchartDiagram, MermaidSyntaxError> {
    let mut nodes: indexmap::IndexMap<String, FlowchartNode> = indexmap::IndexMap::new();
    let mut edges: Vec<FlowchartEdge> = Vec::new();
    let mut subgraphs: Vec<FlowchartSubgraph> = Vec::new();
    let mut stack: Vec<(usize, usize, String)> = Vec::new();
    let mut explicit: HashSet<String> = HashSet::new();
    let mut referenced: HashMap<String, HashSet<String>> = HashMap::new();
    let mut next_id = 0usize;
    let mut direction = DEFAULT_DIRECTION;

    macro_rules! track {
        ($t:expr) => {{
            let id = ensure_node(&mut nodes, $t);
            if has_explicit_shape($t) {
                explicit.insert(id.clone());
            }
            for (si, _, _) in stack.iter() {
                let oid = subgraphs[*si].id.clone();
                referenced.entry(id.clone()).or_default().insert(oid);
            }
            id
        }};
    }

    for source in meaningful_numbered_mermaid_lines(content) {
        let line = &source.text;
        if line.chars().count() > MAX_FLOWCHART_LINE_LENGTH {
            return Err(MermaidSyntaxError::with_reason(
                MermaidDiagramKind::Flowchart,
                source.line_number,
                line,
                "Flowchart statement is too long",
            ));
        }
        if has_internal_separator(line) {
            return Err(MermaidSyntaxError::new(
                MermaidDiagramKind::Flowchart,
                source.line_number,
                line,
            ));
        }
        if let Ok(Some(h)) = header_re().captures(line) {
            direction = normalize_direction(cap(&h, 2));
            continue;
        }
        if ignored_re().is_match(line).unwrap_or(false) {
            continue;
        }
        if let Ok(Some(m)) = subgraph_re().captures(line) {
            let (id, label) = parse_subgraph_token(
                cap(&m, 1).expect("capture group is mandatory in the pattern"),
                subgraphs.len(),
            );
            let parent = stack.last().map(|(i, _, _)| subgraphs[*i].id.clone());
            subgraphs.push(FlowchartSubgraph {
                id,
                label,
                node_ids: vec![],
                parent_id: parent,
                direction: None,
            });
            let si = subgraphs.len() - 1;
            stack.push((si, source.line_number, line.clone()));
            continue;
        }
        if line.eq_ignore_ascii_case("end") {
            if stack.is_empty() {
                return Err(MermaidSyntaxError::with_reason(
                    MermaidDiagramKind::Flowchart,
                    source.line_number,
                    line,
                    "Unexpected \"end\" without an open subgraph",
                ));
            }
            stack.pop();
            continue;
        }
        let current = stack.last().map(|(i, _, _)| *i);
        if let Ok(Some(dm)) = subgraph_direction_re().captures(line) {
            let Some(cur) = current else {
                return Err(MermaidSyntaxError::with_reason(
                    MermaidDiagramKind::Flowchart,
                    source.line_number,
                    line,
                    "A \"direction\" statement requires an open subgraph",
                ));
            };
            subgraphs[cur].direction = Some(normalize_direction(cap(&dm, 1)));
            continue;
        }
        let ops = parse_edge_operators(line);
        if !ops.is_empty() {
            let mut groups: Vec<Vec<String>> = Vec::new();
            groups.push(
                split_node_group(&line[..ops[0].index])
                    .iter()
                    .map(|g| strip_node_token(g))
                    .collect(),
            );
            for (oi, op) in ops.iter().enumerate() {
                let end = ops.get(oi + 1).map(|o| o.index).unwrap_or(line.len());
                groups.push(
                    split_node_group(&line[op.end..end])
                        .iter()
                        .map(|g| strip_node_token(g))
                        .collect(),
                );
            }
            if groups.iter().all(|g| g.iter().all(|t| !t.is_empty())) {
                if groups
                    .iter()
                    .any(|g| g.iter().any(|t| !is_supported_node_token(t)))
                {
                    return Err(MermaidSyntaxError::new(
                        MermaidDiagramKind::Flowchart,
                        source.line_number,
                        line,
                    ));
                }
                let chain: Vec<Vec<String>> = groups
                    .iter()
                    .map(|g| g.iter().map(|t| track!(t)).collect())
                    .collect();
                for nid in chain.iter().flatten() {
                    if nodes.contains_key(nid) {
                        add_to_subgraph(&mut subgraphs, current, nid);
                    }
                }
                for (i, op) in ops.iter().enumerate() {
                    for from in &chain[i] {
                        for to in &chain[i + 1] {
                            edges.push(FlowchartEdge {
                                id: next_id,
                                from: from.clone(),
                                to: to.clone(),
                                label: op.label.clone(),
                                style: op.style,
                                no_arrowhead: !op.arrowhead,
                                source_arrowhead: op.source_arrowhead,
                                order_only: op.order_only,
                            });
                            next_id += 1;
                        }
                    }
                }
                continue;
            }
        }
        let group = split_node_group(line);
        if group.iter().all(|t| is_supported_node_token(t)) {
            for t in &group {
                let s = strip_node_token(t);
                let id = track!(&s);
                add_to_subgraph(&mut subgraphs, current, &id);
            }
            continue;
        }
        return Err(MermaidSyntaxError::new(
            MermaidDiagramKind::Flowchart,
            source.line_number,
            line,
        ));
    }
    if let Some((_, ln, sl)) = stack.last() {
        return Err(MermaidSyntaxError::with_reason(
            MermaidDiagramKind::Flowchart,
            *ln,
            sl,
            "Unclosed subgraph; expected \"end\"",
        ));
    }
    resolve_subgraph_endpoints(&mut nodes, &edges, &mut subgraphs, &explicit, &referenced);
    Ok(FlowchartDiagram {
        direction,
        nodes: nodes.into_values().collect(),
        edges,
        subgraphs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ids(d: &FlowchartDiagram) -> Vec<(&str, &str, FlowchartNodeShape)> {
        d.nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str(), n.shape))
            .collect()
    }
    #[test]
    fn parses_standard() {
        let d=parse_mermaid_flowchart_diagram("flowchart TD\n  Start([Start]):::focus --> Form[Collect Details]\n  Form -->|valid| Store[(Orders DB)]:::store\n  Form -- invalid --> Review(Manual Review)\n  Review --> Decision{Approved?}").unwrap();
        assert_eq!(d.direction, FlowchartDirection::Td);
        assert_eq!(
            ids(&d),
            vec![
                ("Start", "Start", FlowchartNodeShape::Rounded),
                ("Form", "Collect Details", FlowchartNodeShape::Box),
                ("Store", "Orders DB", FlowchartNodeShape::Database),
                ("Review", "Manual Review", FlowchartNodeShape::Rounded),
                ("Decision", "Approved?", FlowchartNodeShape::Decision)
            ]
        );
        let e: Vec<(&str, &str, &str)> = d
            .edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.label.as_str()))
            .collect();
        assert_eq!(
            e,
            vec![
                ("Start", "Form", ""),
                ("Form", "Store", "valid"),
                ("Form", "Review", "invalid"),
                ("Review", "Decision", "")
            ]
        );
    }
    #[test]
    fn decodes_entities() {
        let d = parse_mermaid_flowchart_diagram(
            "flowchart LR\n  A[HMAC verify &lt;3s &amp; continue] -->|result &#x2265; 1| B[Done]",
        )
        .unwrap();
        assert_eq!(
            d.nodes.iter().find(|n| n.id == "A").unwrap().label,
            "HMAC verify <3s & continue"
        );
        assert_eq!(d.edges[0].label, "result ≥ 1");
    }
    #[test]
    fn quoted_multiline() {
        let d=parse_mermaid_flowchart_diagram("flowchart TD\n  A -->|\"fs: watcher/fff off<br/>events.persist: true<br/>mcp.stdio: false<br/>A --> B\"| B").unwrap();
        assert_eq!(d.edges.len(), 1);
        assert_eq!(
            d.edges[0].label,
            "fs: watcher/fff off<br/>events.persist: true<br/>mcp.stdio: false<br/>A --> B"
        );
    }
    #[test]
    fn chained_styled() {
        let d = parse_mermaid_flowchart_diagram(
            "flowchart LR\n  A -->|plain| B -.->|retry| C ==>|done| D",
        )
        .unwrap();
        let g: Vec<(&str, &str, &str, Option<FlowchartEdgeStyle>)> = d
            .edges
            .iter()
            .map(|e| (e.from.as_str(), e.to.as_str(), e.label.as_str(), e.style))
            .collect();
        assert_eq!(
            g,
            vec![
                ("A", "B", "plain", None),
                ("B", "C", "retry", Some(FlowchartEdgeStyle::Dashed)),
                ("C", "D", "done", Some(FlowchartEdgeStyle::Thick))
            ]
        );
    }
    #[test]
    fn undirected_bidir() {
        let d = parse_mermaid_flowchart_diagram("flowchart LR\n  A --- B --- C").unwrap();
        assert!(d.edges.iter().all(|e| e.no_arrowhead));
        let d=parse_mermaid_flowchart_diagram("flowchart LR\n  DB[(Durable Object SQLite)]\n  API[Slack API]\n  DB -. no shared transaction .- API\n  API <--> DB").unwrap();
        assert_eq!(d.edges[0].label, "no shared transaction");
        assert_eq!(d.edges[0].style, Some(FlowchartEdgeStyle::Dashed));
        assert!(d.edges[0].no_arrowhead);
        assert!(d.edges[1].source_arrowhead);
    }
    #[test]
    fn amp_groups() {
        let d = parse_mermaid_flowchart_diagram("flowchart LR\n  A & B --> C").unwrap();
        assert_eq!(d.edges.len(), 2);
        assert_eq!(d.edges[0].from, "A");
        assert_eq!(d.edges[1].from, "B");
        assert!(parse_mermaid_flowchart_diagram("flowchart LR\n  A & --> B").is_err());
    }
    #[test]
    fn subgraphs() {
        let d = parse_mermaid_flowchart_diagram(
            "flowchart TD\n  subgraph outer [Outer]\n    direction LR\n    A --> B\n  end",
        )
        .unwrap();
        assert_eq!(d.subgraphs.len(), 1);
        assert_eq!(d.subgraphs[0].id, "outer");
        assert_eq!(d.subgraphs[0].label, "Outer");
        assert_eq!(d.subgraphs[0].direction, Some(FlowchartDirection::Lr));
        assert_eq!(d.subgraphs[0].node_ids, vec!["A", "B"]);
        assert!(parse_mermaid_flowchart_diagram("flowchart LR\n  subgraph G\n    A\n").is_err());
        assert!(parse_mermaid_flowchart_diagram("flowchart LR\n  end").is_err());
    }
    #[test]
    fn detects() {
        assert!(is_mermaid_flowchart_diagram("flowchart LR\n  A --> B"));
        assert!(is_mermaid_flowchart_diagram("\n%% c\ngraph TD\n  A --> B"));
        assert!(!is_mermaid_flowchart_diagram("sequenceDiagram\n  A->>B"));
    }
    #[test]
    fn invisible_link() {
        let d=parse_mermaid_flowchart_diagram("flowchart LR\n  subgraph before [Before]\n    T1[read] --> F1[write]\n  end\n  subgraph after [After]\n    T2[same] --> E[env]\n  end\n  before ~~~ after").unwrap();
        let last = d.edges.last().unwrap();
        assert!(last.order_only);
        assert_eq!(last.from, "before");
        assert_eq!(last.to, "after");
        assert!(!d.nodes.iter().any(|n| n.id == "before" || n.id == "after"));
    }
    #[test]
    fn inline_no_spaces() {
        let d = parse_mermaid_flowchart_diagram("flowchart LR\n  A-->|x|B").unwrap();
        assert_eq!(d.edges[0].label, "x");
    }
}

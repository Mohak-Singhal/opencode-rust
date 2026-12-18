//! Catalog rendering and inventory diffing (`render`/`update` in
//! `codemode/catalog.ts`; extracted from `catalog.rs`, re-exported at `catalog::`,
//! with the instruction texts `EMPTY_CATALOG`/`REMOVED_CATALOG`).

use std::collections::HashSet;

use super::{
    CatalogEntry, CatalogNamespace, CatalogTool, Listing, NamespaceSummary, Summary, UPDATE_BUDGET,
    cost, namespace_line, utf16_len,
};
use crate::tool_runtime::{SEARCH_SIGNATURE, ToolDescription, tool_expression};

fn header() -> String {
    format!(
        "# Code Mode\n\nThe tools and namespaces below, and `search`, cannot be called directly: they only work as JavaScript inside `execute`. Every other tool you have is a normal tool call: call it directly, never inside `execute`.\n\nTools with signatures below are ready to call on `tools` with `await`. For any other tool (standalone tools without signatures, or tools in a namespace) call `search(...)` first and use the exact `path` and `signature` it returns, for example `await tools.github.get_issue({{ ... }})`. Search before saying you can't do something. Never guess names or arguments.\n\n- {SEARCH_SIGNATURE}"
    )
}

fn search_note() -> String {
    format!(
        "You can also look up tools that aren't listed with the global `search(...)` function inside `execute`. Before calling a tool that is not listed, find it this way. Do not guess tool names. Each result's `path` is the complete call expression: write it out as code, for example `await tools.ns.tool_name({{ ... }})`. Do not use it as a key such as `tools[path]`.\n\n- {SEARCH_SIGNATURE}"
    )
}

pub const EMPTY_CATALOG: &str = "No Code Mode tools are currently available. Later Code Mode catalog updates may add or remove tools. Do not call `execute` unless there is at least one available Code Mode tool.";
pub const REMOVED_CATALOG: &str = "The `execute` tool is no longer available. Permitted tools are now available as direct tool calls.";

fn complete(catalog: &Summary) -> bool {
    catalog
        .namespaces
        .iter()
        .all(|ns| ns.entries.len() == ns.tools.len())
}

fn is_single_tool(ns: &NamespaceSummary) -> bool {
    ns.tools.len() == 1 && ns.tools[0] == ns.name
}

fn unindent_top_level_entry(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (i, part) in line.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            if let Some(rest) = part
                .strip_prefix("  ")
                .filter(|_| part.starts_with("    //"))
            {
                out.push_str(rest);
            } else {
                out.push_str(part);
            }
        } else {
            out.push_str(part.strip_prefix("  ").unwrap_or(part));
        }
    }
    out
}

fn indent_namespace_entry(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 32);
    for (i, part) in line.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            if !part.starts_with("    //") {
                out.push_str("  ");
            }
        }
        out.push_str(part);
    }
    out
}

pub fn render(catalog: &Summary) -> String {
    if catalog.total == 0 {
        return EMPTY_CATALOG.into();
    }
    let mut tool_lines: Vec<String> = Vec::new();
    let mut other_lines: Vec<String> = Vec::new();
    let mut ns_lines: Vec<String> = Vec::new();

    for ns in &catalog.namespaces {
        if is_single_tool(ns) {
            if ns.entries.is_empty() {
                let expr = tool_expression(&ns.name);
                match ns.description.as_deref().filter(|d| !d.is_empty()) {
                    Some(d) => other_lines.push(format!("- {expr} // {d}")),
                    None => other_lines.push(format!("- {expr}")),
                }
            } else {
                for entry in &ns.entries {
                    tool_lines.push(unindent_top_level_entry(&entry.line));
                }
            }
        } else {
            let has_shown = !ns.entries.is_empty();
            let has_hidden = ns.entries.len() < ns.tools.len();
            let suffix = if has_shown && has_hidden {
                " (more: search)"
            } else {
                ""
            };
            match ns.description.as_deref().filter(|d| !d.is_empty()) {
                Some(d) => ns_lines.push(format!("- {} // {d}{suffix}", ns.name)),
                None => ns_lines.push(format!("- {}{suffix}", ns.name)),
            }
            for entry in &ns.entries {
                ns_lines.push(indent_namespace_entry(&entry.line));
            }
        }
    }

    let mut sections = vec![header()];
    if !tool_lines.is_empty() || !other_lines.is_empty() {
        let mut lines = tool_lines;
        if !other_lines.is_empty() {
            lines.push(
                "Other tools (look up the signature with `search(...)` before calling):".into(),
            );
            lines.extend(other_lines);
        }
        sections.push(format!("## Tools\n\n{}", lines.join("\n")));
    }
    if !ns_lines.is_empty() {
        sections.push(format!(
            "## Namespaces\n\nA namespace is not a tool. Call `search({{ namespace }})` to find its tools.\n{}",
            ns_lines.join("\n")
        ));
    }
    sections.join("\n\n")
}

struct Diff<'a, A> {
    added: Vec<&'a A>,
    removed: Vec<&'a A>,
    changed: Vec<(&'a A, &'a A)>,
}

/// `Instructions.diffByKey`.
fn diff_by_key<'a, A>(
    previous: &'a [A],
    current: &'a [A],
    key: impl Fn(&A) -> String,
    changed: impl Fn(&A, &A) -> bool,
) -> Diff<'a, A> {
    let current_keys: HashSet<String> = current.iter().map(&key).collect();
    // Map semantics: the last previous value for a key wins.
    let previous_by_key = |k: &str| previous.iter().rev().find(|v| key(v) == k);
    Diff {
        added: current
            .iter()
            .filter(|v| previous_by_key(&key(v)).is_none())
            .collect(),
        removed: previous
            .iter()
            .filter(|v| !current_keys.contains(&key(v)))
            .collect(),
        changed: current
            .iter()
            .filter_map(|v| {
                previous_by_key(&key(v))
                    .filter(|before| changed(before, v))
                    .map(|before| (before, v))
            })
            .collect(),
    }
}

/// `fit(listings, budget)`: the leading listings whose cost fits `budget`.
fn fit(listings: Vec<Listing>, budget: f64) -> Vec<Listing> {
    let mut total = 0i64;
    let end = listings.iter().position(|entry| {
        total += cost(&entry.line);
        total as f64 > budget
    });
    match end {
        Some(end) => listings.into_iter().take(end).collect(),
        None => listings,
    }
}

/// The instruction text when the catalog changes between steps (`update`): what changed for the model — namespaces
/// and tools that came or went, and signatures it was shown that changed, even if they are no longer shown — when
/// that is shorter than the whole catalog restated. `None` when nothing the model was told changed. `lookup` gives
/// any current tool's listing.
pub fn update(
    previous: &Summary,
    current: &Summary,
    lookup: &dyn Fn(&str) -> Option<Listing>,
) -> Option<String> {
    let replacement = format!(
        "The Code Mode tool catalog has changed. This catalog supersedes the previous Code Mode tool catalog.\n\n{}",
        render(current)
    );
    if current.total == 0 || previous.total == 0 {
        return Some(replacement);
    }
    let namespaces = diff_by_key(
        &previous.namespaces,
        &current.namespaces,
        |n| n.name.clone(),
        |b, a| b.description != a.description,
    );
    // A namespace whose description changed is restated as if new.
    let restated: Vec<&NamespaceSummary> = namespaces
        .added
        .iter()
        .copied()
        .chain(namespaces.changed.iter().map(|(_, c)| *c))
        .collect();
    let unchanged: HashSet<&str> = current
        .namespaces
        .iter()
        .map(|n| n.name.as_str())
        .filter(|name| !restated.iter().any(|r| r.name == *name))
        .collect();
    let kept = |path: &str| unchanged.contains(path.split('.').next().unwrap_or(path));
    let before: indexmap::IndexSet<&str> = previous
        .namespaces
        .iter()
        .flat_map(|n| n.tools.iter().map(String::as_str))
        .collect();
    let after: indexmap::IndexSet<&str> = current
        .namespaces
        .iter()
        .flat_map(|n| n.tools.iter().map(String::as_str))
        .collect();
    let added: Vec<&str> = after
        .iter()
        .copied()
        .filter(|path| kept(path) && !before.contains(path))
        .collect();
    let removed: Vec<&str> = before
        .iter()
        .copied()
        .filter(|path| kept(path) && !after.contains(path))
        .collect();
    let changed: Vec<Listing> = previous
        .namespaces
        .iter()
        .flat_map(|n| n.entries.iter())
        .filter(|entry| kept(&entry.path) && after.contains(entry.path.as_str()))
        .filter_map(|entry| lookup(&entry.path).filter(|listing| listing.line != entry.line))
        .collect();
    let groups = restated.len() + usize::from(!added.is_empty());
    let budget = if complete(current) {
        f64::INFINITY
    } else {
        UPDATE_BUDGET / (if groups == 0 { 1 } else { groups }) as f64
    };

    let mut parts = vec!["The Code Mode tool catalog has changed.".to_string()];
    if !restated.is_empty() {
        let mut lines = vec!["New tools are available:".to_string()];
        for namespace in &restated {
            let shown = fit(
                namespace
                    .tools
                    .iter()
                    .filter_map(|path| lookup(path))
                    .collect(),
                budget,
            );
            lines.push(namespace_line(namespace, Some(shown.len())));
            lines.extend(shown.into_iter().map(|entry| entry.line));
        }
        parts.push(lines.join("\n"));
    }
    if !added.is_empty() {
        let shown = fit(
            added.iter().filter_map(|path| lookup(path)).collect(),
            budget,
        );
        let rest = added.len() - shown.len();
        let mut lines =
            vec!["New tools are available in addition to those previously listed:".to_string()];
        lines.extend(shown.into_iter().map(|entry| entry.line));
        if rest != 0 {
            lines.push(format!("  - {rest} more; search for them"));
        }
        parts.push(lines.join("\n"));
    }
    if complete(previous) && !complete(current) {
        parts.push(search_note());
    }
    if !changed.is_empty() {
        let mut lines =
            vec!["Changed tool listings supersede the previously listed ones:".to_string()];
        lines.extend(changed.into_iter().map(|entry| entry.line));
        parts.push(lines.join("\n"));
    }
    if !removed.is_empty() {
        parts.push(format!(
            "The following tools are no longer available and must not be called: {}.",
            removed
                .iter()
                .map(|path| tool_expression(path))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !namespaces.removed.is_empty() {
        parts.push(format!(
            "The following tool namespaces are no longer available and must not be used: {}.",
            namespaces
                .removed
                .iter()
                .map(|n| format!("`{}`", n.name))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if parts.len() == 1 {
        return None;
    }
    let delta = parts.join("\n\n");
    Some(if utf16_len(&delta) < utf16_len(&replacement) {
        delta
    } else {
        replacement
    })
}

/// Builds the catalog inventory tree from a runtime catalog, namespace metadata, and pinned paths (core's
/// `CodeModeTool.catalog` + `renderCatalog`).
pub fn inventory(
    catalog: &[ToolDescription],
    namespaces: &[(String, Option<String>)],
    pinned: &HashSet<String>,
) -> Vec<CatalogEntry> {
    #[derive(Default)]
    struct Node {
        tool: Option<CatalogTool>,
        namespace: Option<Option<String>>,
        children: Vec<(String, Node)>,
    }
    fn get<'a>(root: &'a mut Node, path: &str) -> &'a mut Node {
        let mut node = root;
        for name in path.split('.') {
            let i = match node.children.iter().position(|(n, _)| n == name) {
                Some(i) => i,
                None => {
                    node.children.push((name.to_string(), Node::default()));
                    node.children.len() - 1
                }
            };
            node = &mut node.children[i].1;
        }
        node
    }
    let mut root = Node::default();
    for (name, description) in namespaces {
        get(&mut root, name).namespace = Some(description.clone());
    }
    for tool in catalog {
        let node = get(&mut root, &tool.path);
        node.tool = Some(CatalogTool {
            name: tool
                .path
                .rsplit('.')
                .next()
                .unwrap_or(&tool.path)
                .to_string(),
            description: tool.description.clone(),
            signature: tool.signature.clone(),
            pinned: Some(pinned.contains(&tool.path)),
        });
    }
    fn render_node(node: &Node) -> Vec<CatalogEntry> {
        let mut children: Vec<&(String, Node)> = node.children.iter().collect();
        children.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let mut out = Vec::new();
        for (name, child) in children {
            let tools = render_node(child);
            let namespace = if child.namespace.is_none() && tools.is_empty() {
                None
            } else {
                Some(CatalogEntry::Namespace(CatalogNamespace {
                    name: name.clone(),
                    description: child.namespace.clone().flatten(),
                    tools,
                }))
            };
            match (&child.tool, namespace) {
                (None, None) => {}
                (None, Some(ns)) => out.push(ns),
                (Some(t), None) => out.push(CatalogEntry::Tool(t.clone())),
                (Some(t), Some(ns)) => {
                    out.push(CatalogEntry::Tool(t.clone()));
                    out.push(ns);
                }
            }
        }
        out
    }
    render_node(&root)
}

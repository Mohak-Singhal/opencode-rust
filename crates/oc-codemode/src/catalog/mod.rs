//! Model-facing Code Mode catalog: inline-budget summarization and the instruction texts. Port of
//! `packages/core/src/codemode/{catalog,instructions}.ts` and the catalog half of `codemode/tool.ts`.

use serde::{Deserialize, Serialize};

mod render;

pub use render::{EMPTY_CATALOG, REMOVED_CATALOG, inventory, render, update};

/// A catalog tool leaf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTool {
    pub name: String,
    pub description: String,
    pub signature: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pinned: Option<bool>,
}

/// A catalog namespace with nested entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogNamespace {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    pub tools: Vec<CatalogEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CatalogEntry {
    Tool(CatalogTool),
    Namespace(CatalogNamespace),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub path: String,
    pub line: String,
}

/// A namespace as the stored summary records it. `tools` holds every tool's path, so an update can tell a new tool
/// from one that was not shown. Field order is the hashed JSON's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceSummary {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    pub tools: Vec<String>,
    pub entries: Vec<Listing>,
}

/// `CodeModeCatalog.Summary` (2.2.7): a summary stored in the older shape (no namespace `tools`) does not decode, so
/// a resumed session gets the whole catalog again. Unknown keys are ignored, as Effect's decoding does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub total: usize,
    pub namespaces: Vec<NamespaceSummary>,
}

const DESCRIPTION_LIMIT: usize = 2_000;
const CHARACTERS_PER_TOKEN: f64 = 4.0;
/// Inline budget in "tokens" (characters / 4, rounded).
pub const INLINE_BUDGET: usize = 500;
/// What the new listings of an update may cost while the catalog is partial.
const UPDATE_BUDGET: f64 = 1_000.0;

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `cost(text)`: `Math.round(length / 4)`.
pub fn cost(text: &str) -> i64 {
    ((utf16_len(text) as f64 / CHARACTERS_PER_TOKEN) + 0.5).floor() as i64
}

fn js_lt(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| (c as u32) < 0x10000 && crate::number::is_js_whitespace(c as u16))
}

fn js_trim_end(s: &str) -> &str {
    s.trim_end_matches(|c: char| (c as u32) < 0x10000 && crate::number::is_js_whitespace(c as u16))
}

fn utf16_prefix(s: &str, units: usize) -> String {
    let u: Vec<u16> = s.encode_utf16().take(units).collect();
    String::from_utf16_lossy(&u)
}

fn first_sentence(line: &str) -> String {
    let bytes = line.as_bytes();
    for (i, ch) in line.char_indices() {
        if matches!(ch, '.' | '!' | '?') {
            let next = i + ch.len_utf8();
            if next == bytes.len() || line[next..].starts_with(char::is_whitespace) {
                return line[..next].to_string();
            }
        }
    }
    line.to_string()
}

struct FlatTool {
    path: String,
    description: String,
    signature: String,
    pinned: bool,
}

fn flatten(
    entries: &[CatalogEntry],
    path: &[String],
    tools: &mut Vec<FlatTool>,
    namespaces: &mut Vec<(String, Option<String>)>,
) {
    for entry in entries {
        match entry {
            CatalogEntry::Tool(t) => {
                let mut p = path.to_vec();
                p.push(t.name.clone());
                tools.push(FlatTool {
                    path: p.join("."),
                    description: t.description.clone(),
                    signature: t.signature.clone(),
                    pinned: t.pinned == Some(true),
                });
            }
            CatalogEntry::Namespace(ns) => {
                let mut next = path.to_vec();
                next.push(ns.name.clone());
                let key = next.join(".");
                if let Some(existing) = namespaces.iter_mut().find(|(k, _)| *k == key) {
                    existing.1 = ns.description.clone();
                } else {
                    namespaces.push((key, ns.description.clone()));
                }
                flatten(&ns.tools, &next, tools, namespaces);
            }
        }
    }
}

/// `listing(entry)`: the tool's signature and the first line of its description, cut to 1997 UTF-16 units plus
/// `...`. A pinned tool shows its whole description, each further line as a `    // ` comment (2.4.1, #65493).
fn listing(tool: &FlatTool) -> Listing {
    if tool.pinned {
        let mut lines = js_trim(&tool.description).split('\n');
        let first = lines.next().unwrap_or("");
        let suffix = if first.is_empty() {
            String::new()
        } else {
            format!(" // {}", js_trim_end(first))
        };
        let mut out = vec![format!("  - {}{}", tool.signature, suffix)];
        out.extend(lines.map(|line| js_trim_end(&format!("    // {line}")).to_string()));
        return Listing {
            path: tool.path.clone(),
            line: out.join("\n"),
        };
    }
    let first_line = js_trim(tool.description.split('\n').next().unwrap_or("")).to_string();
    let description = if utf16_len(&first_line) > DESCRIPTION_LIMIT {
        format!("{}...", utf16_prefix(&first_line, DESCRIPTION_LIMIT - 3))
    } else {
        first_line
    };
    let suffix = if description.is_empty() {
        String::new()
    } else {
        format!(" // {description}")
    };
    Listing {
        path: tool.path.clone(),
        line: format!("  - {}{}", tool.signature, suffix),
    }
}

/// `- name (N tools[, K shown | , none shown])[ // description]`, where `shown` defaults to the listed entries.
pub fn namespace_line(namespace: &NamespaceSummary, shown: Option<usize>) -> String {
    let shown = shown.unwrap_or(namespace.entries.len());
    let total = namespace.tools.len();
    let count = if total == 1 {
        "1 tool".to_string()
    } else {
        format!("{total} tools")
    };
    let label = if shown == total {
        count
    } else if shown == 0 {
        format!("{count}, none shown")
    } else {
        format!("{count}, {shown} shown")
    };
    match &namespace.description {
        None => format!("- {} ({label})", namespace.name),
        Some(d) => format!("- {} ({label}) // {d}", namespace.name),
    }
}

/// Keeps every namespace visible, then selects full listings one per namespace per round, in path order, until the
/// inline budget is exhausted; a namespace stops at its first listing that does not fit. Pinned listings are always
/// shown. The selection depends only on the tools.
pub fn summarize(inventory: &[CatalogEntry], budget: Option<usize>) -> Summary {
    let budget = budget.unwrap_or(INLINE_BUDGET) as i64;
    let mut tools = Vec::new();
    let mut namespace_meta = Vec::new();
    flatten(inventory, &[], &mut tools, &mut namespace_meta);
    let mut groups: Vec<(String, Vec<&FlatTool>)> = Vec::new();
    for tool in &tools {
        let name = tool
            .path
            .split('.')
            .next()
            .unwrap_or(&tool.path)
            .to_string();
        match groups.iter_mut().find(|(n, _)| *n == name) {
            Some(g) => g.1.push(tool),
            None => groups.push((name, vec![tool])),
        }
    }
    groups.sort_by(|a, b| js_lt(&a.0, &b.0));

    struct Ns<'a> {
        summary: NamespaceSummary,
        order: Vec<&'a FlatTool>,
        index: usize,
    }
    let mut namespaces: Vec<Ns> = groups
        .into_iter()
        .map(|(name, mut entries)| {
            let is_single_tool = entries.len() == 1 && entries[0].path == name;
            let description = namespace_meta
                .iter()
                .find(|(k, _)| *k == name)
                .and_then(|(_, d)| d.clone())
                .or_else(|| {
                    if is_single_tool && !entries[0].pinned {
                        let first =
                            js_trim(entries[0].description.split('\n').next().unwrap_or(""));
                        let sentence = first_sentence(first);
                        (!sentence.is_empty()).then_some(sentence)
                    } else {
                        None
                    }
                });
            entries.sort_by(|a, b| js_lt(&a.path, &b.path));
            let summary = NamespaceSummary {
                name,
                description,
                tools: entries.iter().map(|e| e.path.clone()).collect(),
                entries: entries
                    .iter()
                    .filter(|e| e.pinned)
                    .map(|e| listing(e))
                    .collect(),
            };
            Ns {
                summary,
                order: entries.into_iter().filter(|e| !e.pinned).collect(),
                index: 0,
            }
        })
        .collect();

    let mut remaining = budget
        - namespaces
            .iter()
            .map(|ns| {
                cost(&namespace_line(
                    &NamespaceSummary {
                        entries: Vec::new(),
                        ..ns.summary.clone()
                    },
                    None,
                ))
            })
            .sum::<i64>()
        - namespaces
            .iter()
            .flat_map(|ns| ns.summary.entries.iter())
            .map(|l| cost(&l.line))
            .sum::<i64>();
    let mut active: Vec<bool> = vec![true; namespaces.len()];
    while active.iter().any(|a| *a) {
        for (i, ns) in namespaces.iter_mut().enumerate() {
            if !active[i] {
                continue;
            }
            let candidate = ns.order.get(ns.index).map(|tool| listing(tool));
            match candidate {
                Some(candidate) if cost(&candidate.line) <= remaining => {
                    remaining -= cost(&candidate.line);
                    ns.summary.entries.push(candidate);
                    ns.index += 1;
                    if ns.index == ns.order.len() {
                        active[i] = false;
                    }
                }
                _ => active[i] = false,
            }
        }
    }
    Summary {
        total: tools.len(),
        namespaces: namespaces.into_iter().map(|ns| ns.summary).collect(),
    }
}

/// `lookup(inventory)`: any tool's listing as the catalog would show it (the last tool of a path wins).
pub fn lookup(
    inventory: &[CatalogEntry],
) -> impl Fn(&str) -> Option<Listing> + Send + Sync + 'static {
    let mut tools = Vec::new();
    flatten(inventory, &[], &mut tools, &mut Vec::new());
    let mut listings: std::collections::HashMap<String, Listing> = std::collections::HashMap::new();
    for tool in &tools {
        listings.insert(tool.path.clone(), listing(tool));
    }
    move |path| listings.get(path).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, sig: &str, desc: &str) -> CatalogEntry {
        CatalogEntry::Tool(CatalogTool {
            name: name.into(),
            description: desc.into(),
            signature: sig.into(),
            pinned: None,
        })
    }

    fn alpha(description: &str, pinned: bool) -> Vec<CatalogEntry> {
        vec![CatalogEntry::Namespace(CatalogNamespace {
            name: "alpha".into(),
            description: None,
            tools: vec![CatalogEntry::Tool(CatalogTool {
                name: "one".into(),
                description: description.into(),
                signature: "tools.alpha.one(): Promise<void>".into(),
                pinned: Some(pinned),
            })],
        })]
    }

    /// `codemode/catalog.test.ts` "limits inline descriptions to 2,000 characters" (2.4.1, #65493).
    #[test]
    fn limits_inline_descriptions_to_2000_characters() {
        let listing = lookup(&alpha(&"x".repeat(2_001), false))("alpha.one").unwrap();
        let description = listing.line.split(" // ").nth(1).unwrap();
        assert_eq!(description.len(), 2_000);
        assert!(description.ends_with("..."));
    }

    /// "shows pinned tools' full descriptions"
    #[test]
    fn shows_pinned_tools_full_descriptions() {
        let long = "x".repeat(2_001);
        let summary = summarize(
            &alpha(&format!("Summary  \n\n  indented {long}\nLast\n"), true),
            Some(0),
        );
        assert_eq!(
            summary.namespaces[0].entries[0].line,
            format!(
                "  - tools.alpha.one(): Promise<void> // Summary\n    //\n    //   indented {long}\n    // Last"
            )
        );
    }

    #[test]
    fn complete_catalog() {
        let inv = vec![CatalogEntry::Namespace(CatalogNamespace {
            name: "github".into(),
            description: Some("GitHub".into()),
            tools: vec![tool(
                "list",
                "tools.github.list(): Promise<void>",
                "List things\nmore",
            )],
        })];
        let summary = summarize(&inv, None);
        assert_eq!(summary.total, 1);
        assert_eq!(summary.namespaces[0].entries.len(), 1);
        let text = render(&summary);
        assert!(text.ends_with("## Namespaces\n\nA namespace is not a tool. Call `search({ namespace })` to find its tools.\n- github // GitHub\n  - tools.github.list(): Promise<void> // List things"));
        assert!(
            text.contains("Tools with signatures below are ready to call on `tools` with `await`.")
        );
    }

    #[test]
    fn partial_catalog_respects_budget() {
        let tools: Vec<CatalogEntry> = (0..50)
            .map(|i| {
                tool(
                    &format!("t{i:02}"),
                    &format!("tools.ns.t{i:02}({{ x: string }}): Promise<void>"),
                    "d",
                )
            })
            .collect();
        let inv = vec![CatalogEntry::Namespace(CatalogNamespace {
            name: "ns".into(),
            description: None,
            tools,
        })];
        let summary = summarize(&inv, Some(100));
        let shown = summary.namespaces[0].entries.len();
        assert!(shown < 50);
        let text = render(&summary);
        assert!(text.contains("## Namespaces\n\nA namespace is not a tool. Call `search({ namespace })` to find its tools.\n- ns (more: search)"));
    }
}

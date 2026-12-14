//! Building the tool tree from entries, the search index and catalog, `search` requests, and path resolution with
//! its error texts.

use std::sync::{Arc, OnceLock};

use serde_json::{Map, Value as Json, json};

use super::calls::decode_search_input;
use super::ranking::split_words;
use super::{
    Node, Prepared, SearchEntry, ToolDef, ToolDescription, ToolEntry, compare_text, signature_of,
    tool_expression,
};
use crate::data::quote;
use crate::interp::errors::{DiagnosticKind, JsResult, tool_runtime_error};
use crate::tool_schema::input_properties;

/// One flattened tool: (dotted path, definition, namespace chain).
type FlatTool = (String, Arc<ToolDef>, Vec<Option<String>>);

fn flatten(
    node: &Node,
    path: &mut Vec<String>,
    namespaces: &[Option<String>],
    out: &mut Vec<FlatTool>,
) {
    let mut next = namespaces.to_vec();
    if let Some(ns) = &node.namespace {
        next.push(ns.clone());
    }
    if let Some(tool) = &node.tool {
        out.push((path.join("."), tool.clone(), next.clone()));
    }
    for (name, child) in &node.children {
        path.push(name.clone());
        flatten(child, path, &next, out);
        path.pop();
    }
}

impl Prepared {
    /// Builds the tool trie. Dots in paths are namespace separators; the last tool for a canonical path wins.
    pub fn new(entries: Vec<ToolEntry>) -> Result<Prepared, String> {
        let mut root = Node::default();
        for entry in entries {
            let path = match &entry {
                ToolEntry::Tool(t) => t.path.clone(),
                ToolEntry::Namespace { path, .. } => path.clone(),
            };
            let mut current = &mut root;
            for segment in path.split('.') {
                if segment.is_empty() {
                    return Err(format!("Tool name '{path}' contains an empty segment."));
                }
                current = current.child(segment);
            }
            match entry {
                ToolEntry::Tool(t) => current.tool = Some(Arc::new(*t)),
                ToolEntry::Namespace { description, .. } => current.namespace = Some(description),
            }
        }
        Ok(Prepared {
            root,
            index: OnceLock::new(),
            words: OnceLock::new(),
            exact: OnceLock::new(),
        })
    }

    pub fn search_index(&self) -> &[SearchEntry] {
        self.index.get_or_init(|| {
            let mut tools = Vec::new();
            flatten(&self.root, &mut Vec::new(), &[], &mut tools);
            tools.sort_by(|a, b| compare_text(&a.0, &b.0));
            tools
                .into_iter()
                .enumerate()
                .map(|(position, (path, tool, namespaces))| {
                    let segments: Vec<String> = path.split('.').map(String::from).collect();
                    let name = segments.last().cloned().unwrap_or_default();
                    let texts = [
                        vec![name.clone()],
                        segments[..segments.len() - 1].to_vec(),
                        vec![tool.description.clone()],
                        namespaces
                            .into_iter()
                            .map(Option::unwrap_or_default)
                            .collect(),
                        // Parameter names only: their descriptions are half of all words and didn't improve ranking.
                        input_properties(&tool.input)
                            .into_iter()
                            .map(|p| p.name)
                            .collect(),
                    ];
                    SearchEntry {
                        position,
                        name_length: split_words(&name).len(),
                        texts,
                        description: ToolDescription {
                            signature: signature_of(&ToolDef {
                                path: path.clone(),
                                ..(*tool).clone()
                            }),
                            path,
                            description: tool.description.clone(),
                        },
                    }
                })
                .collect()
        })
    }

    /// Structured descriptors (path, description, generated signature) for every visible tool, sorted by path.
    pub fn catalog(&self) -> Vec<ToolDescription> {
        self.search_index()
            .iter()
            .map(|e| e.description.clone())
            .collect()
    }

    pub fn search_json(&self, input: Option<&Json>) -> Result<Json, String> {
        let request = decode_search_input(input)?;
        Ok(self.search(&request))
    }

    pub fn tool_def(&self, path: &str) -> Option<Arc<ToolDef>> {
        let segments = path.split('.').map(String::from).collect::<Vec<_>>();
        self.lookup(&segments).and_then(|node| node.tool.clone())
    }

    /// Reconstructs the effective tool and namespace entries for an isolated runtime.
    pub fn entries(&self) -> Vec<ToolEntry> {
        fn collect(node: &Node, path: &mut Vec<String>, entries: &mut Vec<ToolEntry>) {
            let name = path.join(".");
            if let Some(tool) = &node.tool {
                entries.push(ToolEntry::Tool(Box::new((**tool).clone())));
            }
            if let Some(description) = &node.namespace {
                entries.push(ToolEntry::Namespace {
                    path: name,
                    description: description.clone(),
                });
            }
            for (segment, child) in &node.children {
                path.push(segment.clone());
                collect(child, path, entries);
                path.pop();
            }
        }
        let mut entries = Vec::new();
        collect(&self.root, &mut Vec::new(), &mut entries);
        entries
    }

    pub(super) fn lookup(&self, segments: &[String]) -> Option<&Node> {
        let mut node = &self.root;
        for s in segments {
            node = node.get(s)?;
        }
        Some(node)
    }

    pub(super) fn search(&self, request: &Map<String, Json>) -> Json {
        let index = self.search_index();
        let query = request
            .get("query")
            .and_then(|q| q.as_str())
            .unwrap_or("")
            .to_string();
        let offset = request
            .get("offset")
            .and_then(|o| o.as_f64())
            .unwrap_or(0.0) as usize;
        let limit = request
            .get("limit")
            .and_then(|o| o.as_f64())
            .unwrap_or(10.0) as usize;
        let mut ns = request
            .get("namespace")
            .and_then(|n| n.as_str())
            .map(String::from);
        if let Some(n) = &ns
            && !index
                .iter()
                .any(|e| e.description.path.starts_with("tools."))
        {
            if n == "tools" {
                ns = None;
            } else if let Some(rest) = n.strip_prefix("tools.") {
                ns = Some(rest.to_string());
            }
        }
        let trimmed = query.trim_matches(|c: char| {
            (c as u32) < 0x10000 && crate::number::is_js_whitespace(c as u16)
        });
        let path_query = trimmed.strip_prefix("tools.").unwrap_or(trimmed);
        let exact = if path_query.is_empty() {
            None
        } else {
            let lookup = self.exact_lookup();
            [
                lookup.paths.get(path_query),
                lookup.expressions.get(trimmed),
            ]
            .into_iter()
            .flatten()
            .filter_map(|position| index.get(*position))
            .filter(|entry| {
                ns.as_ref().is_none_or(|ns| {
                    entry.description.path == *ns
                        || entry.description.path.starts_with(&format!("{ns}."))
                })
            })
            .min_by_key(|entry| entry.position)
        };
        let ranked = if let Some(entry) = exact {
            vec![entry]
        } else {
            let scoped: Vec<&SearchEntry> = match &ns {
                None => index.iter().collect(),
                Some(ns) => index
                    .iter()
                    .filter(|e| {
                        e.description.path == *ns
                            || e.description.path.starts_with(&format!("{ns}."))
                    })
                    .collect(),
            };
            self.rank(&scoped, path_query)
        };
        let items: Vec<Json> = ranked
            .iter()
            .skip(offset)
            .take(limit)
            .map(|e| {
                json!({
                    "path": tool_expression(&e.description.path),
                    "description": e.description.description,
                    "signature": e.description.signature,
                })
            })
            .collect();
        let remaining = ranked.len().saturating_sub(offset + items.len());
        let next = if remaining > 0 {
            json!({ "offset": offset + items.len() })
        } else {
            Json::Null
        };
        json!({ "items": items, "remaining": remaining, "next": next })
    }

    pub(super) fn namespace_keys(&self, path: &[std::rc::Rc<str>]) -> JsResult<Vec<String>> {
        let segments = canonical_segments(path);
        match self.lookup(&segments) {
            Some(node) => Ok(node.children.iter().map(|(n, _)| n.clone()).collect()),
            None => Err(tool_runtime_error(
                DiagnosticKind::UnknownTool,
                format!("Unknown tool namespace '{}'.", segments.join(".")),
                Vec::new(),
            )),
        }
    }

    pub(super) fn resolve(&self, segments: &[String]) -> JsResult<Arc<ToolDef>> {
        let Some(node) = self.lookup(segments) else {
            let name = segments.join(".");
            let ns = if segments.len() > 1 && self.root.get(&segments[0]).is_some() {
                Some(&segments[0])
            } else {
                None
            };
            let index = self.search_index();
            let candidates: Vec<&SearchEntry> = match ns {
                Some(ns) => index
                    .iter()
                    .filter(|e| e.description.path.starts_with(&format!("{ns}.")))
                    .collect(),
                None => index.iter().collect(),
            };
            let query = match ns {
                Some(_) => segments[1..].join(" "),
                None => name.clone(),
            };
            let closest = self
                .rank(&candidates, &query)
                .first()
                .map(|e| e.description.path.clone());
            let message = match closest {
                Some(c) => format!(
                    "Unknown tool '{name}'. Did you mean {}?",
                    tool_expression(&c)
                ),
                None => format!("Unknown tool '{name}'."),
            };
            return Err(tool_runtime_error(
                DiagnosticKind::UnknownTool,
                message,
                vec!["Use search to find available tools.".into()],
            ));
        };
        if let Some(tool) = &node.tool {
            return Ok(tool.clone());
        }
        let name = segments.join(".");
        let prefix = format!("{name}.");
        let under: Vec<&SearchEntry> = self
            .search_index()
            .iter()
            .filter(|e| e.description.path.starts_with(&prefix))
            .collect();
        let ranked = self.rank(&under, segments.last().map(String::as_str).unwrap_or(""));
        let shown: Vec<String> = ranked
            .iter()
            .copied()
            .chain(
                under
                    .iter()
                    .copied()
                    .filter(|e| !ranked.iter().any(|r| std::ptr::eq(*r, *e))),
            )
            .take(3)
            .map(|e| tool_expression(&e.description.path))
            .collect();
        let more = under.len() - shown.len();
        let message = if shown.is_empty() {
            format!("Tool '{name}' is not callable.")
        } else {
            format!(
                "Tool '{name}' is not callable, it is a namespace. Did you mean {}?",
                disjunction(&shown)
            )
        };
        let suggestion = if more > 0 {
            format!(
                "{more} more under '{name}'. Use search({{ namespace: {} }}) to list them.",
                quote(&name)
            )
        } else {
            "Use search to find available tools.".to_string()
        };
        Err(tool_runtime_error(
            DiagnosticKind::UnknownTool,
            message,
            vec![suggestion],
        ))
    }
}

/// `new Intl.ListFormat("en", { type: "disjunction" }).format(items)`.
fn disjunction(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} or {b}"),
        [init @ .., last] => format!("{}, or {last}", init.join(", ")),
    }
}

pub(super) fn canonical_segments(path: &[std::rc::Rc<str>]) -> Vec<String> {
    path.iter()
        .flat_map(|s| s.split('.').map(String::from).collect::<Vec<_>>())
        .collect()
}

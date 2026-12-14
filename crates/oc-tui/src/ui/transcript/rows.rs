//! Build and group transcript rows from session messages.

use std::collections::HashSet;

use crate::api::types::{Content, Message};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PartRef {
    pub message: String,
    pub part: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupKind {
    Activity,
    Reasoning,
    Exploration,
    Instructions,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Entry {
    Message(String),
    CompactionQueued(String),
    Part(PartRef),
    Footer(String),
    TurnUsage(Vec<String>),
}

/// A transcript node grouped with its entries' (closes-previous, reasoning-done) marks.
type TranscriptNode = (Node, Vec<(bool, Option<bool>)>);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Entry(Entry),
    Group {
        kind: GroupKind,
        children: Vec<Node>,
        size: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    Entry(Entry),
    Group {
        kind: GroupKind,
        children: Vec<Node>,
        completed: bool,
        pending: Vec<PartRef>,
    },
}

struct Proj {
    entry: Entry,
    path: Vec<GroupKind>,
    closes_previous: bool,
    reasoning_done: Option<bool>,
}

fn append_node(nodes: &mut Vec<Node>, entry: Entry, path: &[GroupKind]) {
    let Some(kind) = path.first() else {
        nodes.push(Node::Entry(entry));
        return;
    };
    if let Some(Node::Group {
        kind: k,
        children,
        size,
    }) = nodes.last_mut()
        && k == kind
    {
        *size += 1;
        append_node(children, entry, &path[1..]);
        return;
    }
    let mut children = Vec::new();
    append_node(&mut children, entry, &path[1..]);
    nodes.push(Node::Group {
        kind: *kind,
        children,
        size: 1,
    });
}

pub fn reasoning_content(text: &str) -> String {
    text.replacen("[REDACTED]", "", 1).trim().to_string()
}

pub fn canonical_tool(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "task" => "subagent",
        "apply_patch" => "patch",
        n => n,
    }
}

const EXPLORATION: [&str; 5] = ["read", "glob", "grep", "webfetch", "websearch"];

fn part_path(part: &Content, verbosity: &str) -> Vec<GroupKind> {
    if let Content::Tool(t) = part
        && t.name.to_lowercase() == "question"
    {
        return vec![];
    }
    let mut p = Vec::new();
    if verbosity == "low" && !matches!(part, Content::Text { .. }) {
        p.push(GroupKind::Activity);
    }
    match part {
        Content::Reasoning { .. } => p.push(GroupKind::Reasoning),
        Content::Tool(t) if EXPLORATION.contains(&t.name.to_lowercase().as_str()) => {
            p.push(GroupKind::Exploration)
        }
        _ => {}
    }
    p
}

pub fn instruction_paths(m: &Message) -> Vec<String> {
    if m.kind != "synthetic" {
        return vec![];
    }
    m.metadata
        .as_ref()
        .and_then(|md| md.get("instruction"))
        .and_then(|i| i.get("paths"))
        .and_then(|p| p.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// `reduceSessionRows` + compaction-queued insertion + pending partition.
pub fn build_rows(
    messages: &[Message],
    inputs: &HashSet<String>,
    pending_compactions: &[String],
    turn_tokens: bool,
    verbosity: &str,
    blocked: &HashSet<String>,
) -> Vec<Row> {
    build_rows_with(
        messages,
        inputs,
        pending_compactions,
        turn_tokens,
        verbosity,
        blocked,
        is_legacy(messages),
    )
}

/// Histories without `idle` markers use the legacy turn rules.
pub fn is_legacy(messages: &[Message]) -> bool {
    !messages.iter().rev().any(|m| m.kind == "idle")
}

/// [`build_rows`] with the legacy flag given explicitly, so a suffix of the message list can be
/// rebuilt on its own (the flag is a property of the whole list).
pub fn build_rows_with(
    messages: &[Message],
    inputs: &HashSet<String>,
    pending_compactions: &[String],
    turn_tokens: bool,
    verbosity: &str,
    blocked: &HashSet<String>,
    legacy: bool,
) -> Vec<Row> {
    let running_compactions: Vec<&Message> = messages
        .iter()
        .filter(|m| m.kind == "compaction" && m.status.as_deref() == Some("running"))
        .collect();
    let mut pending: HashSet<String> = running_compactions.iter().map(|m| m.id.clone()).collect();
    pending.extend(inputs.iter().cloned());
    let mut steps: Vec<&Message> = Vec::new();
    let mut entries: Vec<Proj> = Vec::new();
    let flush = |entries: &mut Vec<Proj>, steps: &mut Vec<&Message>| {
        if !turn_tokens {
            return;
        }
        let ids: Vec<String> = steps
            .iter()
            .filter(|s| s.tokens.as_ref().is_some_and(|t| t.total() > 0.0))
            .map(|s| s.id.clone())
            .collect();
        steps.clear();
        if ids.is_empty() {
            return;
        }
        entries.push(Proj {
            entry: Entry::TurnUsage(ids),
            path: vec![],
            closes_previous: true,
            reasoning_done: None,
        });
    };
    let ordered: Vec<&Message> = messages
        .iter()
        .filter(|m| !pending.contains(&m.id))
        .chain(running_compactions.iter().copied())
        .chain(messages.iter().filter(|m| inputs.contains(&m.id)))
        .collect();
    // An execution failure that repeats the error of the turn's last step or compaction is already on screen.
    let mut shown_error: Option<&crate::api::types::SessionError> = None;
    for m in ordered {
        if m.kind != "assistant" {
            if m.kind == "idle" {
                if let Some(err) = &m.error
                    && shown_error.is_none_or(|s| s.kind != err.kind || s.message != err.message)
                {
                    entries.push(Proj {
                        entry: Entry::Message(m.id.clone()),
                        path: vec![],
                        closes_previous: true,
                        reasoning_done: None,
                    });
                }
                shown_error = None;
                flush(&mut entries, &mut steps);
                continue;
            }
            if m.kind == "synthetic" && m.description.as_deref().unwrap_or("").trim().is_empty() {
                continue;
            }
            if m.kind == "compaction" && m.status.as_deref() != Some("running") {
                shown_error = if m.status.as_deref() == Some("failed") {
                    m.error.as_ref()
                } else {
                    None
                };
            }
            let path = if instruction_paths(m).is_empty() {
                vec![]
            } else if verbosity == "low" {
                vec![GroupKind::Activity, GroupKind::Instructions]
            } else {
                vec![GroupKind::Instructions]
            };
            entries.push(Proj {
                entry: Entry::Message(m.id.clone()),
                path,
                closes_previous: !pending.contains(&m.id),
                reasoning_done: None,
            });
            continue;
        }
        steps.push(m);
        shown_error = m.error.as_ref();
        let (mut text_n, mut reason_n) = (0, 0);
        for part in &m.content {
            let pid = match part {
                Content::Tool(t) => t.id.clone(),
                Content::Text { .. } => {
                    text_n += 1;
                    format!("text:{}", text_n - 1)
                }
                Content::Reasoning { .. } => {
                    reason_n += 1;
                    format!("reasoning:{}", reason_n - 1)
                }
            };
            match part {
                Content::Text { text, .. } | Content::Reasoning { text, .. }
                    if text.trim().is_empty() =>
                {
                    continue;
                }
                _ => {}
            }
            let done = match part {
                Content::Reasoning { time, .. } => {
                    Some(time.as_ref().and_then(|t| t.completed).is_some())
                }
                _ => None,
            };
            entries.push(Proj {
                entry: Entry::Part(PartRef {
                    message: m.id.clone(),
                    part: pid,
                }),
                path: part_path(part, verbosity),
                closes_previous: true,
                reasoning_done: done,
            });
        }
        let terminal = m
            .finish
            .as_deref()
            .is_some_and(|f| f != "tool-calls" && f != "unknown")
            || m.error.is_some();
        if terminal || m.retry.is_some() {
            entries.push(Proj {
                entry: Entry::Footer(m.id.clone()),
                path: vec![],
                closes_previous: true,
                reasoning_done: None,
            });
        }
        if terminal && legacy {
            flush(&mut entries, &mut steps);
        }
    }
    // Group adjacent entries.
    let mut nodes: Vec<TranscriptNode> = Vec::new();
    for p in entries {
        let meta = (p.closes_previous, p.reasoning_done);
        match (nodes.last_mut(), p.path.first()) {
            (
                Some((
                    Node::Group {
                        kind,
                        children,
                        size,
                    },
                    metas,
                )),
                Some(k),
            ) if kind == k => {
                *size += 1;
                append_node(children, p.entry, &p.path[1..]);
                metas.push(meta);
            }
            _ => {
                let mut v = Vec::new();
                append_node(&mut v, p.entry, &p.path);
                nodes.push((v.pop().expect("append_node pushed one node"), vec![meta]));
            }
        }
    }
    let n = nodes.len();
    let mut rows = Vec::new();
    let firsts: Vec<(bool, bool)> = nodes
        .iter()
        .map(|(node, metas)| {
            (
                matches!(node, Node::Group { .. }),
                metas.first().map(|m| m.0).unwrap_or(true),
            )
        })
        .collect();
    for (i, (node, metas)) in nodes.into_iter().enumerate() {
        match node {
            Node::Entry(e) => rows.push(Row::Entry(e)),
            Node::Group { kind, children, .. } => {
                let next = if i + 1 < n { Some(firsts[i + 1]) } else { None };
                let completed = next.is_some_and(|(is_group, closes)| is_group || closes)
                    || (kind == GroupKind::Reasoning && metas.iter().all(|m| m.1 == Some(true)));
                rows.push(Row::Group {
                    kind,
                    children,
                    completed,
                    pending: vec![],
                });
            }
        }
    }
    // Partition permission-blocked tools to the end of exploration groups.
    for row in rows.iter_mut() {
        if let Row::Group {
            kind,
            children,
            pending,
            ..
        } = row
            && (*kind == GroupKind::Exploration || *kind == GroupKind::Activity)
        {
            let is_blocked =
                |n: &Node| matches!(n, Node::Entry(Entry::Part(r)) if blocked.contains(&r.part));
            if *kind == GroupKind::Exploration {
                let (b, nb): (Vec<Node>, Vec<Node>) = children.drain(..).partition(is_blocked);
                children.extend(nb);
                children.extend(b);
            }
            let mut refs = Vec::new();
            collect_refs(children, &mut refs);
            *pending = refs
                .into_iter()
                .filter(|r| blocked.contains(&r.part))
                .collect();
        }
    }
    // Pending compactions go before the first pending input row.
    let pos = rows
        .iter()
        .position(|r| matches!(r, Row::Entry(Entry::Message(id)) if inputs.contains(id)))
        .unwrap_or(rows.len());
    for (k, id) in pending_compactions.iter().enumerate() {
        rows.insert(pos + k, Row::Entry(Entry::CompactionQueued(id.clone())));
    }
    rows
}

fn collect_refs(nodes: &[Node], out: &mut Vec<PartRef>) {
    for n in nodes {
        match n {
            Node::Entry(Entry::Part(r)) => out.push(r.clone()),
            Node::Entry(_) => {}
            Node::Group { children, .. } => collect_refs(children, out),
        }
    }
}

pub(super) fn collect_entries<'a>(nodes: &'a [Node], out: &mut Vec<&'a Entry>) {
    for n in nodes {
        match n {
            Node::Entry(e) => out.push(e),
            Node::Group { children, .. } => collect_entries(children, out),
        }
    }
}

fn first_ref(nodes: &[Node]) -> Option<(String, String)> {
    for n in nodes {
        match n {
            Node::Entry(Entry::Part(r)) => return Some((r.message.clone(), r.part.clone())),
            Node::Entry(Entry::Message(id)) => return Some((id.clone(), "message".into())),
            Node::Entry(_) => {}
            Node::Group { children, .. } => {
                if let Some(r) = first_ref(children) {
                    return Some(r);
                }
            }
        }
    }
    None
}

/// `groupID`: `JSON([messageID, partID, kind, level])`.
pub fn group_id(kind: GroupKind, children: &[Node], level: usize) -> String {
    let (m, p) = first_ref(children).unwrap_or_default();
    let k = match kind {
        GroupKind::Activity => "activity",
        GroupKind::Reasoning => "reasoning",
        GroupKind::Exploration => "exploration",
        GroupKind::Instructions => "instructions",
    };
    serde_json::json!([m, p, k, level]).to_string()
}

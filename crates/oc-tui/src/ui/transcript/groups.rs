//! Rendering of grouped rows (tool and reasoning groups), activity summaries, and turn usage.

use super::parts::{md_lines, render_part, resolve_part, tool_images, warn60};
use super::rows::{
    Entry, GroupKind, Node, PartRef, canonical_tool, collect_entries, group_id, instruction_paths,
    reasoning_content,
};
use super::tools::str_of;
use super::{RCtx, inline_row, pad, render_entry, s};
use crate::api::types::{Content, Message, ToolPart};
use crate::ui::text::{Click, SLine, Seg, bold, fg};
use crate::util::locale;
use serde_json::Value;
use std::collections::HashSet;

pub(super) fn group_lines(
    ctx: &RCtx,
    kind: GroupKind,
    children: &[Node],
    completed: bool,
    pending: &[PartRef],
    level: usize,
    light: bool,
) -> Vec<SLine> {
    let th = ctx.t();
    let id = group_id(kind, children, level);
    let verbosity = ctx.config.verbosity();
    let default_open =
        verbosity == "high" && matches!(kind, GroupKind::Exploration | GroupKind::Instructions);
    let expanded = ctx.is_expanded(&id, default_open);
    let mut entries = Vec::new();
    collect_entries(children, &mut entries);
    let is_pending = |e: &Entry| matches!(e, Entry::Part(r) if pending.iter().any(|p| p == r));
    let click = Some(Click::ToggleGroup(id.clone()));
    let mut out = Vec::new();
    let render_children = |mode: &str| -> Vec<SLine> {
        let mut v = Vec::new();
        let (outside, tool_images) = (ctx.images_outside.get(), ctx.tool_images.get());
        for n in children {
            match n {
                Node::Group {
                    kind: k,
                    children: c,
                    ..
                } => {
                    ctx.images_outside.set(outside || mode == "tool");
                    ctx.tool_images.set(true);
                    v.extend(group_lines(ctx, *k, c, true, &[], level + 1, light));
                    ctx.images_outside.set(outside);
                    ctx.tool_images.set(tool_images);
                }
                Node::Entry(e) => {
                    if is_pending(e) {
                        continue;
                    }
                    ctx.tool_images.set(mode != "tool");
                    if mode == "thought" {
                        if let Entry::Part(r) = e
                            && let Some(m) = ctx.message(&r.message)
                            && let Some(Content::Reasoning { text, .. }) = resolve_part(m, &r.part)
                        {
                            let content = reasoning_content(text);
                            if content.is_empty() {
                                continue;
                            }
                            v.push(SLine::blank());
                            let bar =
                                vec![pad(3), s("┃", th.dec(th.background.raised.base)), pad(1)];
                            for l in md_lines(ctx, &content, ctx.width.saturating_sub(5), true) {
                                v.push(l.prefixed(&bar));
                            }
                        }
                    } else {
                        v.extend(render_entry(ctx, e, light));
                    }
                    ctx.tool_images.set(tool_images);
                }
            }
        }
        v
    };
    match kind {
        GroupKind::Reasoning => {
            let thoughts: Vec<(&Message, &Content)> = entries
                .iter()
                .filter(|e| !is_pending(e))
                .filter_map(|e| match e {
                    Entry::Part(r) => {
                        let m = ctx.message(&r.message)?;
                        let p = resolve_part(m, &r.part)?;
                        match p {
                            Content::Reasoning { text, .. }
                                if !reasoning_content(text).is_empty() =>
                            {
                                Some((m, p))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect();
            if thoughts.is_empty() {
                return out;
            }
            if ctx.config.thinking() != "hide" {
                // Not grouped: each part renders individually, separated by row gaps.
                let mut first = true;
                for e in &entries {
                    let lines = render_entry(ctx, e, light);
                    if lines.is_empty() {
                        continue;
                    }
                    if !first {
                        out.push(SLine::blank());
                    }
                    first = false;
                    out.extend(lines);
                }
                return out;
            }
            // Latest title.
            let mut latest: Option<String> = None;
            for (m, p) in &thoughts {
                if let Content::Reasoning { text, time, .. } = p {
                    match reasoning_title(&reasoning_content(text)) {
                        Some(t) => latest = Some(t),
                        None => {
                            if time.as_ref().and_then(|t| t.completed).is_some()
                                || m.time.completed.is_some()
                            {
                                latest = None;
                            }
                        }
                    }
                }
            }
            let duration: i64 = thoughts
                .iter()
                .map(|(_, p)| match p {
                    Content::Reasoning { time: Some(t), .. } => {
                        t.completed.map(|c| (c - t.created).max(0)).unwrap_or(0)
                    }
                    _ => 0,
                })
                .sum();
            let color = if !completed {
                th.text.base
            } else if expanded {
                th.text.feedback.warning.base
            } else {
                warn60(ctx)
            };
            let pending_label = latest
                .as_ref()
                .map(|l| format!("Thinking: {l}"))
                .unwrap_or_else(|| "Thinking".into());
            let mut label = if completed {
                "Thought".to_string()
            } else {
                pending_label.clone()
            };
            if completed
                && !expanded
                && let Some(l) = &latest
            {
                label.push_str(&format!(": {l}"));
            }
            if completed && thoughts.len() > 1 {
                label.push_str(&format!(" · {} steps", thoughts.len()));
            }
            if completed && duration > 0 {
                label.push_str(&format!(" · {}", locale::duration(duration)));
            }
            // opencode-rs: the busy status line says "Thinking…" (with the title) while a thought is in progress, so the
            // collapsed live row is not drawn too; it appears as "Thought · <duration>" once the thought completes.
            if !completed && !expanded {
                return out;
            }
            out.extend(inline_row(
                ctx,
                if expanded { "-" } else { "+" },
                color,
                completed,
                false,
                false,
                !completed,
                &pending_label,
                vec![s(label, color)],
                None,
                None,
                click,
            ));
            if expanded {
                out.extend(render_children("thought"));
            }
        }
        GroupKind::Exploration => {
            let tools: Vec<&ToolPart> = entries
                .iter()
                .filter(|e| !is_pending(e))
                .filter_map(|e| match e {
                    Entry::Part(r) => match resolve_part(ctx.message(&r.message)?, &r.part)? {
                        Content::Tool(t) => Some(t),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            if ctx.config.grouping() == "none" {
                let mut first = true;
                for e in &entries {
                    let lines = render_entry(ctx, e, light);
                    if lines.is_empty() {
                        continue;
                    }
                    if !first {
                        out.push(SLine::blank());
                    }
                    first = false;
                    out.extend(lines);
                }
                return out;
            }
            let done = completed
                || (!tools.is_empty() && tools.iter().all(|t| t.time.completed.is_some()));
            if !tools.is_empty() {
                let mut counts: Vec<(String, usize)> = Vec::new();
                for t in &tools {
                    let n = canonical_tool(&t.name);
                    let name = match n {
                        "grep" | "glob" | "websearch" => "search",
                        "webfetch" => "fetch",
                        o => o,
                    }
                    .to_string();
                    match counts.iter_mut().find(|(k, _)| *k == name) {
                        Some((_, c)) => *c += 1,
                        None => counts.push((name, 1)),
                    }
                }
                let names: Vec<String> = counts
                    .iter()
                    .map(|(n, c)| {
                        let plural = if *c == 1 {
                            n.clone()
                        } else if n == "search" || n == "fetch" {
                            format!("{n}es")
                        } else {
                            format!("{n}s")
                        };
                        format!("{c} {plural}")
                    })
                    .collect();
                let label = format!(
                    "{}: {}",
                    if done { "Explored" } else { "Exploring" },
                    names.join(", ")
                );
                out.extend(inline_row(
                    ctx,
                    if done { "→" } else { "✱" },
                    th.text.muted,
                    done,
                    false,
                    false,
                    !done,
                    &label,
                    vec![s(label.clone(), th.text.muted)],
                    None,
                    None,
                    click,
                ));
                if expanded {
                    out.extend(render_children("tool"));
                }
            }
            if !ctx.images_outside.get() {
                out.extend(tool_images(ctx, &tools));
            }
        }
        GroupKind::Instructions => {
            let mut files: HashSet<String> = HashSet::new();
            for e in &entries {
                if let Entry::Message(id) = e
                    && let Some(m) = ctx.message(id)
                {
                    files.extend(instruction_paths(m));
                }
            }
            let n = files.len();
            out.extend(inline_row(
                ctx,
                "◈",
                th.text.muted,
                true,
                false,
                false,
                false,
                "",
                vec![s(
                    format!(
                        "Instructions: {n} {}",
                        if n == 1 { "file" } else { "files" }
                    ),
                    th.text.muted,
                )],
                None,
                None,
                click,
            ));
            if expanded {
                out.extend(render_children("normal"));
            }
        }
        GroupKind::Activity => {
            let (label, active) = activity_summary(ctx, &entries, pending, completed);
            if !label.is_empty() {
                out.extend(inline_row(
                    ctx,
                    if expanded { "−" } else { "+" },
                    th.text.muted,
                    true,
                    false,
                    false,
                    !expanded && active,
                    &label,
                    vec![s(label.clone(), th.text.muted)],
                    None,
                    None,
                    click,
                ));
                if expanded {
                    let mut first = true;
                    for n in children {
                        let lines = match n {
                            Node::Group {
                                kind: k,
                                children: c,
                                ..
                            } => group_lines(ctx, *k, c, true, &[], level + 1, light),
                            Node::Entry(e) if !is_pending(e) => render_entry(ctx, e, light),
                            _ => vec![],
                        };
                        if lines.is_empty() {
                            continue;
                        }
                        out.push(SLine::blank());
                        let _ = first;
                        first = false;
                        out.extend(lines);
                    }
                }
            }
        }
    }
    // Permission-blocked tools stay visible below the collapsed header.
    if level == 0 {
        for r in pending {
            if entries
                .iter()
                .any(|e| matches!(e, Entry::Part(x) if x == r))
            {
                out.extend(render_part(ctx, r));
            }
        }
    }
    out
}

pub fn reasoning_title(text: &str) -> Option<String> {
    let re = regex::Regex::new(r"^\*\*([^*\n]+)\*\*(?:\r?\n\r?\n|$)").unwrap();
    re.captures(text.trim()).map(|c| c[1].trim().to_string())
}

fn activity_summary(
    ctx: &RCtx,
    entries: &[&Entry],
    pending: &[PartRef],
    closed: bool,
) -> (String, bool) {
    let mut counts = [0usize; 6]; // command, edit, thought, read, tool, instruction
    let mut files: HashSet<String> = HashSet::new();
    let mut active_label: Option<String> = None;
    let mut active = false;
    for e in entries {
        match e {
            Entry::Message(id) => {
                if let Some(m) = ctx.message(id) {
                    files.extend(instruction_paths(m));
                }
            }
            Entry::Part(r) => {
                if pending.iter().any(|p| p == r) {
                    continue;
                }
                let Some(m) = ctx.message(&r.message) else {
                    continue;
                };
                let Some(p) = resolve_part(m, &r.part) else {
                    continue;
                };
                match p {
                    Content::Reasoning { text, time, .. } => {
                        let is_active = !closed
                            && time.as_ref().and_then(|t| t.completed).is_none()
                            && m.time.completed.is_none();
                        if is_active {
                            // opencode-rs: no "Thinking…" label of its own; the busy status line shows it.
                            active = true;
                        } else if !reasoning_content(text).is_empty() {
                            counts[2] += 1;
                        }
                    }
                    Content::Tool(t) => {
                        let st = t.state.status.as_str();
                        let is_active = st == "streaming" || st == "running";
                        let name = canonical_tool(&t.name);
                        if is_active {
                            active = true;
                            let noun = match name {
                                "shell" => "command",
                                "execute" => "code",
                                o => o,
                            };
                            active_label.get_or_insert(format!(
                                "{} {noun}…",
                                if st == "streaming" {
                                    "Preparing"
                                } else {
                                    "Running"
                                }
                            ));
                        }
                        if name == "execute" {
                            let calls: Vec<&Value> = if st == "streaming" {
                                vec![]
                            } else {
                                t.state
                                    .metadata
                                    .as_ref()
                                    .and_then(|m| m.get("toolCalls"))
                                    .and_then(|c| c.as_array())
                                    .map(|a| {
                                        a.iter()
                                            .filter(|c| {
                                                matches!(
                                                    str_of(c, "status"),
                                                    Some("completed") | Some("error")
                                                )
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            };
                            for c in &calls {
                                if canonical_tool(str_of(c, "tool").unwrap_or("")) == "read" {
                                    counts[3] += 1;
                                } else {
                                    counts[4] += 1;
                                }
                            }
                            if calls.is_empty() && !is_active {
                                counts[4] += 1;
                            }
                            continue;
                        }
                        if is_active {
                            continue;
                        }
                        match name {
                            "shell" => counts[0] += 1,
                            "read" => counts[3] += 1,
                            "edit" | "write" | "patch" => counts[1] += 1,
                            _ => counts[4] += 1,
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    counts[5] = files.len();
    let names = ["command", "edit", "thought", "read", "tool", "instruction"];
    let label: Vec<String> = counts
        .iter()
        .zip(names)
        .filter(|(c, _)| **c > 0)
        .map(|(c, n)| format!("{c} {n}{}", if *c == 1 { "" } else { "s" }))
        .collect();
    let label = label.join(", ");
    (
        if label.is_empty() {
            active_label.unwrap_or_default()
        } else {
            label
        },
        active,
    )
}

pub(super) fn render_turn_usage(ctx: &RCtx, ids: &[String]) -> Vec<SLine> {
    let th = ctx.t();
    let steps: Vec<&Message> = ids.iter().filter_map(|id| ctx.message(id)).collect();
    let Some(last) = steps.last() else {
        return vec![];
    };
    let t = last.tokens.clone().unwrap_or_default();
    let new = t.input + t.cache.write;
    let total = t.total();
    let text = format!(
        "{} step{} · latest: {} new · {} cached · {} total",
        steps.len(),
        if steps.len() == 1 { "" } else { "s" },
        locale::grouped(new as i64),
        locale::grouped(t.cache.read as i64),
        locale::grouped(total as i64)
    );
    vec![SLine::new(vec![
        pad(3),
        s("+ ", th.text.muted),
        Seg::new("Tokens", bold(fg(th.text.muted))),
        s(format!(": {text}"), th.text.muted),
    ])]
}

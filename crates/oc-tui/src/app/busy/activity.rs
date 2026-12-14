//! Derives the session's current activity (phase, tool label, token count) from store state.

use super::{Inputs, Phase, Status, Turn};
use crate::api::types::*;
use crate::store::Store;
use crate::ui::transcript::{canonical_tool, format_path, reasoning_content, reasoning_title};
use crate::util::locale;
use serde_json::Value;
use std::collections::HashSet;

/// Messages of the current run: after the last `idle` marker (or, for legacy histories without
/// markers, from the last user message), excluding inbox items not delivered yet.
pub fn current<'a>(store: &'a Store, sid: &str) -> Vec<&'a Message> {
    let pending: HashSet<&str> = store
        .pending
        .get(sid)
        .map(|p| p.iter().map(|i| i.id.as_str()).collect())
        .unwrap_or_default();
    let msgs = store.messages(sid);
    let start = match msgs.iter().rposition(|m| m.kind == "idle") {
        Some(i) => i + 1,
        None => msgs
            .iter()
            .rposition(|m| m.kind == "user" && !pending.contains(m.id.as_str()))
            .unwrap_or(0),
    };
    msgs[start..]
        .iter()
        .filter(|m| !pending.contains(m.id.as_str()))
        .collect()
}

/// Whether the session is busy from the client's point of view.
pub fn active(store: &Store, sid: &str, turn: Option<&Turn>) -> bool {
    store.is_running(sid) || turn.is_some()
}

/// Derive the status of a busy session (`None` when idle).
pub fn derive(i: &Inputs) -> Option<Status> {
    if !active(i.store, i.sid, i.turn) {
        return None;
    }
    let cur = current(i.store, i.sid);
    Some(Status {
        phase: phase(i, &cur),
        started: i.turn.map(|t| t.started),
        tokens: tokens(&cur),
    })
}

fn model_name(models: &[ModelInfo], m: Option<&ModelRef>) -> String {
    let Some(m) = m else { return String::new() };
    models
        .iter()
        .find(|x| x.provider_id == m.provider_id && x.id == m.id)
        .map(|x| x.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| m.id.clone())
}

fn phase(i: &Inputs, cur: &[&Message]) -> Phase {
    if i.permission {
        return Phase::Permission;
    }
    if i.question {
        return Phase::Question;
    }
    if i.turn.is_some_and(|t| t.acked.is_none()) {
        return Phase::Sending;
    }
    let waiting =
        |m: Option<&ModelRef>| Phase::Waiting(model_name(i.models, m.or(i.fallback_model)));
    for m in cur.iter().rev() {
        match m.kind.as_str() {
            "assistant" => return assistant_phase(i, m, waiting(m.model.as_ref())),
            "compaction" if m.status.as_deref() == Some("running") => return Phase::Compacting,
            "compaction" => return waiting(None),
            "shell" if m.status.as_deref() == Some("running") => {
                let cmd = m
                    .command
                    .as_deref()
                    .map(first_line)
                    .filter(|c| !c.is_empty());
                return Phase::Shell(cmd, 0);
            }
            "user" | "synthetic" => break,
            _ => continue,
        }
    }
    // No step since the last input.
    let pending = i
        .store
        .pending
        .get(i.sid)
        .map(|p| p.as_slice())
        .unwrap_or(&[]);
    if pending.iter().any(|p| p.kind == "compaction") {
        return Phase::Compacting;
    }
    let undelivered = pending
        .iter()
        .any(|p| p.kind != "compaction" && (p.delivery != "queue" || !i.store.is_running(i.sid)));
    if undelivered || !i.store.is_running(i.sid) {
        return if i.mcp_connecting {
            Phase::ConnectingMcp
        } else {
            Phase::SettingUp
        };
    }
    waiting(None)
}

fn assistant_phase(i: &Inputs, m: &Message, waiting: Phase) -> Phase {
    if m.time.completed.is_some() {
        // Between steps: the next request is being prepared or is out.
        return waiting;
    }
    if let Some(r) = &m.retry {
        return Phase::Retrying {
            at: r.at,
            attempt: r.attempt,
        };
    }
    let running: Vec<&ToolPart> = m
        .content
        .iter()
        .filter_map(|c| match c {
            Content::Tool(t) if t.state.status == "running" => Some(t),
            _ => None,
        })
        .collect();
    let streaming = m.time.streamed.is_none();
    let run = |t: &ToolPart| {
        let more = running.len().saturating_sub(1);
        if canonical_tool(&t.name) == "shell" {
            let cmd = t
                .state
                .input
                .get("command")
                .and_then(|v| v.as_str())
                .map(first_line)
                .filter(|c| !c.is_empty());
            Phase::Shell(cmd, more)
        } else {
            Phase::Running(tool_label(t, i.cwd), more)
        }
    };
    match m.content.last() {
        Some(Content::Tool(t)) if t.state.status == "streaming" && streaming => {
            Phase::Preparing(tool_name(&t.name))
        }
        Some(Content::Tool(t)) if t.state.status == "running" => run(t),
        Some(Content::Reasoning { text, .. }) if streaming => {
            Phase::Thinking(reasoning_title(&reasoning_content(text)))
        }
        Some(Content::Text { .. }) if streaming => Phase::Writing,
        _ => match running.first() {
            Some(t) => run(t),
            None => waiting,
        },
    }
}

fn first_line(s: &str) -> String {
    locale::collapse_ws(s.trim().lines().next().unwrap_or(""))
}

/// Display name of a tool whose input is still streaming.
fn tool_name(name: &str) -> String {
    match canonical_tool(name) {
        "shell" => "shell command".into(),
        "execute" => "code".into(),
        n => n.to_string(),
    }
}

/// Label of a running tool (without the ellipsis).
pub fn tool_label(t: &ToolPart, cwd: Option<&str>) -> String {
    let empty = Value::Object(Default::default());
    let input = if t.state.input.is_object() {
        &t.state.input
    } else {
        &empty
    };
    let get = |k: &str| {
        input
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let path = |k: &str| get(k).map(|p| format_path(p, cwd));
    let with = |verb: &str, arg: Option<String>| match arg {
        Some(a) => format!("{verb} {a}"),
        None => verb.to_string(),
    };
    match canonical_tool(&t.name) {
        "shell" => match get("command").map(first_line) {
            Some(c) => format!("Running shell: {c}"),
            None => "Running shell".into(),
        },
        "read" => with("Reading", path("path")),
        "write" => with("Writing", path("path")),
        "edit" => with("Editing", path("path")),
        "patch" => {
            let re = regex::Regex::new(r"\*\*\* (?:Add|Update|Delete) File: ([^\r\n]+)")
                .expect("constant regex pattern is valid");
            let targets: Vec<String> = get("patchText")
                .map(|p| {
                    re.captures_iter(p)
                        .map(|c| format_path(c[1].trim(), cwd))
                        .collect()
                })
                .unwrap_or_default();
            match targets.len() {
                0 => "Applying patch".into(),
                1 => format!("Patching {}", targets[0]),
                n => format!("Patching {n} files"),
            }
        }
        "glob" => with("Finding files", get("pattern").map(|p| format!("\"{p}\""))),
        "grep" => with("Searching for", get("pattern").map(|p| format!("\"{p}\""))),
        "webfetch" => with("Fetching", get("url").map(str::to_string)),
        "websearch" => match get("query") {
            Some(q) => format!("Searching the web: {q}"),
            None => "Searching the web".into(),
        },
        "subagent" => {
            let agent =
                locale::titlecase(get("agent").or(get("subagent_type")).unwrap_or("general"));
            match get("description") {
                Some(d) => format!("Running {agent} subagent: {d}"),
                None => format!("Running {agent} subagent"),
            }
        }
        "execute" => {
            let call = t
                .state
                .metadata
                .as_ref()
                .and_then(|m| m.get("toolCalls"))
                .and_then(|c| c.as_array())
                .and_then(|calls| {
                    calls
                        .iter()
                        .rev()
                        .find(|c| c.get("status").and_then(|s| s.as_str()) == Some("running"))
                        .and_then(|c| c.get("tool"))
                        .and_then(|t| t.as_str())
                });
            with("Running code", call.map(|c| format!("› {c}")))
        }
        "skill" => with(
            "Loading skill",
            get("id").or(get("name")).map(str::to_string),
        ),
        "question" => "Asking questions".into(),
        _ => format!("Running {}", t.name),
    }
}

/// Output + reasoning tokens of the run: exact for finished steps, `chars / 4` for the step in
/// progress (flagged as estimated).
pub fn tokens(cur: &[&Message]) -> Option<(f64, bool)> {
    let mut known = 0.0;
    let mut chars = 0usize;
    for m in cur.iter().filter(|m| m.kind == "assistant") {
        match &m.tokens {
            Some(t) => known += t.output + t.reasoning,
            None if m.time.completed.is_none() => {
                for c in &m.content {
                    chars += match c {
                        Content::Text { text, .. } | Content::Reasoning { text, .. } => {
                            text.chars().count()
                        }
                        Content::Tool(t) => match &t.state.input {
                            Value::String(s) => s.chars().count(),
                            Value::Null => 0,
                            v => v.to_string().chars().count(),
                        },
                        // reason: fallback arm keeps the match total if variants are added.
                        #[allow(unreachable_patterns)]
                        _ => 0,
                    };
                }
            }
            None => {}
        }
    }
    let estimate = (chars as f64 / 4.0).round();
    let total = known + estimate;
    (total > 0.0).then_some((total, estimate > 0.0))
}

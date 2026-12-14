//! Inline tool summaries, fallback texts, and display paths.

use super::{ToolFrame, ToolInline};
use crate::mini::util::{
    format_path, home_dir, primitive_input_summary, text, web_search_provider_label,
};
use crate::util::locale;
use crate::util::todo::{parse_todos, todo_marker};
use serde_json::{Map, Value};

pub(super) fn list(v: Option<&Value>) -> Vec<Value> {
    v.and_then(|v| v.as_array()).cloned().unwrap_or_default()
}

pub(super) fn span(frame: &ToolFrame) -> String {
    match (frame.start, frame.end) {
        (Some(s), Some(e)) if e > s => locale::duration(e - s),
        _ => String::new(),
    }
}

pub(super) fn tool_error(ctx: &ToolFrame) -> String {
    if !ctx.error.is_empty() {
        return ctx.error.clone();
    }
    let state = text(ctx.state.get("error")).trim().to_string();
    if !state.is_empty() {
        return state;
    }
    ctx.raw.trim().to_string()
}

pub(super) fn fail(ctx: &ToolFrame) -> String {
    let error = tool_error(ctx);
    if !error.is_empty() {
        format!("✖ {} failed: {error}", ctx.name)
    } else {
        format!("✖ {} failed", ctx.name)
    }
}

pub(super) fn fallback_start(ctx: &ToolFrame) -> String {
    let extra = primitive_input_summary(&ctx.input, &[]);
    if extra.is_empty() {
        format!("⚙ {}", ctx.name)
    } else {
        format!("⚙ {} {extra}", ctx.name)
    }
}

pub(super) fn fallback_final(ctx: &ToolFrame) -> String {
    if ctx.status == "error" {
        return fail(ctx);
    }
    if !ctx.status.is_empty() && ctx.status != "completed" {
        return ctx.raw.trim().to_string();
    }
    let time = span(ctx);
    if time.is_empty() {
        format!("{} completed", ctx.name)
    } else {
        format!("{} completed · {time}", ctx.name)
    }
}

/// `toolPath(input, {home, directory})`.
pub fn tool_path(input: Option<&str>, home: bool, directory: Option<&str>) -> String {
    let base = directory
        .map(|d| d.to_string())
        .unwrap_or_else(super::super::util::cwd);
    let h = home.then(home_dir);
    format_path(input, &base, h.as_deref())
}

pub(super) fn display_path(p: &ToolFrame, input: Option<&str>, home: bool) -> String {
    tool_path(input, home, p.directory.as_deref())
}

pub(super) fn input_str(p: &ToolFrame, key: &str) -> Option<String> {
    p.input
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub(super) fn fallback_inline(ctx: &ToolFrame) -> ToolInline {
    let title = if !ctx.input.is_empty() {
        serde_json::to_string(&Value::Object(ctx.input.clone())).unwrap_or_default()
    } else {
        "Unknown".into()
    };
    ToolInline {
        icon: "⚙".into(),
        title: format!("{} {title}", ctx.name),
        ..Default::default()
    }
}

fn count(n: f64, label: &str) -> String {
    format!(
        "{} {label}{}",
        locale::js_number(n),
        if n == 1.0 { "" } else { "es" }
    )
}

fn run_search(p: &ToolFrame, kind: &str, key: &str) -> ToolInline {
    let root = input_str(p, "path").unwrap_or_default();
    let title = format!("{kind} \"{}\"", input_str(p, "pattern").unwrap_or_default());
    let suffix = if root.is_empty() {
        String::new()
    } else {
        format!("in {}", display_path(p, Some(&root), false))
    };
    let description = match p.meta.get(key).and_then(|v| v.as_f64()) {
        None => suffix,
        Some(m) => format!(
            "{suffix}{}{}",
            if suffix.is_empty() { "" } else { " · " },
            count(m, "match")
        ),
    };
    ToolInline {
        icon: "✱".into(),
        title,
        description: Some(description).filter(|d| !d.is_empty()),
        ..Default::default()
    }
}

pub(super) fn run_inline(name: &str, p: &ToolFrame) -> Option<ToolInline> {
    Some(match name {
        "invalid" => ToolInline {
            icon: "✗".into(),
            title: "Invalid Tool".into(),
            block: true,
            body: (p.status == "completed").then(|| p.output.clone()),
            ..Default::default()
        },
        "shell" => ToolInline {
            icon: "$".into(),
            title: input_str(p, "command").unwrap_or_default(),
            block: true,
            body: (p.status == "completed").then(|| p.output.trim().to_string()),
            ..Default::default()
        },
        "write" => ToolInline {
            icon: "←".into(),
            title: format!(
                "Write {}",
                display_path(p, input_str(p, "path").as_deref(), false)
            ),
            block: true,
            body: (p.status == "completed").then(|| p.output.clone()),
            ..Default::default()
        },
        "edit" => {
            let file = list(p.meta.get("files")).into_iter().next();
            let body = file
                .as_ref()
                .and_then(|f| f.get("patch"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    p.meta
                        .get("diff")
                        .and_then(|d| d.as_str())
                        .map(|s| s.to_string())
                });
            ToolInline {
                icon: "←".into(),
                title: format!(
                    "Edit {}",
                    display_path(p, input_str(p, "path").as_deref(), false)
                ),
                block: true,
                body,
                ..Default::default()
            }
        }
        "patch" => {
            let files = p
                .meta
                .get("files")
                .and_then(|f| f.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if files == 0 {
                ToolInline {
                    icon: "%".into(),
                    title: "Patch".into(),
                    ..Default::default()
                }
            } else {
                ToolInline {
                    icon: "%".into(),
                    title: format!("Patch {files} file{}", if files == 1 { "" } else { "s" }),
                    ..Default::default()
                }
            }
        }
        "batch" => {
            let calls = list(p.input.get("tool_calls")).len();
            ToolInline {
                icon: "#".into(),
                title: if calls > 0 {
                    format!("Batch {calls} tool{}", if calls == 1 { "" } else { "s" })
                } else {
                    "Batch".into()
                },
                block: true,
                body: (p.status == "completed").then(|| p.output.clone()),
                ..Default::default()
            }
        }
        "subagent" => {
            let kind = locale::titlecase(
                &input_str(p, "agent")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "unknown".into()),
            );
            let desc = input_str(p, "description").filter(|s| !s.is_empty());
            let icon = if p.status == "error" {
                "✗"
            } else if p.status == "running" {
                "•"
            } else {
                "✓"
            };
            ToolInline {
                icon: icon.into(),
                title: desc.clone().unwrap_or_else(|| format!("{kind} Subagent")),
                description: desc.map(|_| format!("{kind} Agent")),
                ..Default::default()
            }
        }
        "todowrite" => ToolInline {
            icon: "#".into(),
            title: "Todos".into(),
            block: true,
            body: Some(
                parse_todos(p.input.get("todos").unwrap_or(&Value::Null))
                    .iter()
                    .map(|t| format!("{} {}", todo_marker(t.status, false), t.content))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            ..Default::default()
        },
        "question" => {
            let total = list(p.input.get("questions")).len();
            ToolInline {
                icon: "→".into(),
                title: format!(
                    "Asked {total} question{}",
                    if total == 1 { "" } else { "s" }
                ),
                ..Default::default()
            }
        }
        "read" => {
            let file = display_path(p, input_str(p, "path").as_deref(), false);
            let description = primitive_input_summary(&p.input, &["path"]);
            ToolInline {
                icon: "→".into(),
                title: format!("Read {file}"),
                description: Some(description).filter(|d| !d.is_empty()),
                ..Default::default()
            }
        }
        "glob" => run_search(p, "Glob", "count"),
        "grep" => run_search(p, "Grep", "matches"),
        "list" => {
            let dir = text(p.input.get("path"));
            ToolInline {
                icon: "→".into(),
                title: if dir.is_empty() {
                    "List".into()
                } else {
                    format!("List {}", display_path(p, Some(&dir), false))
                },
                ..Default::default()
            }
        }
        "lsp" => ToolInline {
            icon: "→".into(),
            title: lsp_title(&p.input, p.directory.as_deref()),
            ..Default::default()
        },
        "webfetch" => {
            let url = input_str(p, "url").unwrap_or_default();
            ToolInline {
                icon: "%".into(),
                title: if url.is_empty() {
                    "WebFetch".into()
                } else {
                    format!("WebFetch {url}")
                },
                ..Default::default()
            }
        }
        "websearch" => {
            let title = web_search_provider_label(p.meta.get("provider"));
            let query = input_str(p, "query").filter(|q| !q.is_empty());
            ToolInline {
                icon: "◈".into(),
                title: match query {
                    Some(q) => format!("{title} \"{q}\""),
                    None => title,
                },
                ..Default::default()
            }
        }
        "skill" => {
            let name = p
                .meta
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| input_str(p, "id"))
                .unwrap_or_default();
            ToolInline {
                icon: "→".into(),
                title: format!("Skill \"{name}\""),
                ..Default::default()
            }
        }
        _ => return None,
    })
}

pub(super) fn lsp_title(input: &Map<String, Value>, directory: Option<&str>) -> String {
    let op = input
        .get("operation")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("request");
    let file = input
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|p| tool_path(Some(p), false, directory))
        .unwrap_or_default();
    let line = input.get("line").and_then(|v| v.as_f64());
    let ch = input.get("character").and_then(|v| v.as_f64());
    let pos = match (line, ch) {
        (Some(l), Some(c)) => format!(":{}:{}", locale::js_number(l), locale::js_number(c)),
        _ => String::new(),
    };
    if file.is_empty() {
        format!("LSP {op}")
    } else {
        format!("LSP {op} {file}{pos}")
    }
}

pub(super) fn patch_title(file: &Value, directory: Option<&str>) -> String {
    let f = |k: &str| file.get(k).and_then(|v| v.as_str());
    match f("status") {
        Some("added") => format!("# Created {}", tool_path(f("file"), false, directory)),
        Some("deleted") => format!("# Deleted {}", tool_path(f("file"), false, directory)),
        Some("moved") => format!(
            "# Moved {} -> {}",
            tool_path(f("from"), false, directory),
            tool_path(f("file"), false, directory)
        ),
        _ => format!("# Patched {}", tool_path(f("file"), false, directory)),
    }
}

pub(super) fn patch_line(file: &Value, directory: Option<&str>) -> String {
    let f = |k: &str| file.get(k).and_then(|v| v.as_str());
    match f("status") {
        Some("added") => format!("+ Created {}", tool_path(f("file"), false, directory)),
        Some("deleted") => format!("- Deleted {}", tool_path(f("file"), false, directory)),
        Some("moved") => format!(
            "→ Moved {} → {}",
            tool_path(f("from"), false, directory),
            tool_path(f("file"), false, directory)
        ),
        _ => format!("~ Patched {}", tool_path(f("file"), false, directory)),
    }
}

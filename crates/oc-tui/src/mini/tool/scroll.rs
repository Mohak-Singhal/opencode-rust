//! Scrollback text for tool start, progress, and final phases.

use super::inline::{display_path, fail, input_str, list, lsp_title, patch_line, span, tool_error};
use super::{ToolFrame, ToolPhase};
use crate::mini::util::{primitive_input_summary, text, web_search_provider_label};
use crate::util::locale;
use serde_json::Value;

fn scroll_bash_start(p: &ToolFrame) -> String {
    let cmd = input_str(p, "command").unwrap_or_default();
    let wd = input_str(p, "workdir").unwrap_or_default();
    let formatted = if !wd.is_empty() && wd != "." {
        display_path(p, Some(&wd), true)
    } else {
        String::new()
    };
    let dir = if formatted == "." {
        String::new()
    } else {
        formatted
    };
    if !cmd.is_empty() && dir.is_empty() {
        return format!("$ {cmd}");
    }
    if cmd.is_empty() {
        return if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}$")
        };
    }
    format!("{dir}$ {cmd}")
}

pub(super) fn trim_newlines(s: &str) -> &str {
    s.trim_start_matches('\n').trim_end_matches('\n')
}

fn scroll_bash_progress(p: &ToolFrame) -> String {
    let out = locale::strip_ansi(&p.raw);
    let cmd = input_str(p, "command")
        .unwrap_or_default()
        .trim()
        .to_string();
    let fmt = |text: &str| {
        let body = trim_newlines(text);
        if body.is_empty() {
            String::new()
        } else {
            format!("\n{body}")
        }
    };
    if cmd.is_empty() {
        return out.trim_end_matches('\n').to_string();
    }
    let wd_raw = input_str(p, "workdir")
        .unwrap_or_default()
        .trim()
        .to_string();
    let wd = if wd_raw.is_empty() {
        String::new()
    } else {
        display_path(p, Some(&wd_raw), true)
    };
    let lines: Vec<&str> = out.split('\n').collect();
    let first = lines.first().copied().unwrap_or("").trim();
    let second = lines.get(1).copied().unwrap_or("").trim();
    if !wd.is_empty() && (first == wd || first == wd_raw) && second == cmd {
        return fmt(&lines.get(2..).map(|l| l.join("\n")).unwrap_or_default());
    }
    if first == cmd || first == format!("$ {cmd}") {
        return fmt(&lines[1..].join("\n"));
    }
    if !wd.is_empty() && (first == format!("{wd} {cmd}") || first == format!("{wd_raw} {cmd}")) {
        return fmt(&lines[1..].join("\n"));
    }
    fmt(&out)
}

fn scroll_shell_final(p: &ToolFrame) -> String {
    if p.status == "error" {
        return fail(p);
    }
    let code = p.meta.get("exit");
    let time = span(p);
    match code {
        None => {
            if time.is_empty() {
                "shell completed".into()
            } else {
                format!("shell completed · {time}")
            }
        }
        Some(code) => format!(
            "shell completed (exit {}){}",
            super::super::util::js_string(code),
            if time.is_empty() {
                String::new()
            } else {
                format!(" · {time}")
            }
        ),
    }
}

fn scroll_patch_final(p: &ToolFrame) -> String {
    if p.status == "error" {
        return fail(p);
    }
    let files = list(p.meta.get("files"));
    if files.is_empty() {
        let time = span(p);
        return if time.is_empty() {
            "patch".into()
        } else {
            format!("patch · {time}")
        };
    }
    let status = |f: &Value| {
        f.get("status")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string())
    };
    let show_modified = !files
        .iter()
        .any(|f| status(f).is_some_and(|s| !s.is_empty() && s != "modified"));
    let shown: Vec<&Value> = files
        .iter()
        .filter(|f| show_modified || status(f).as_deref() != Some("modified"))
        .collect();
    let mut rows: Vec<String> = shown
        .iter()
        .take(6)
        .map(|f| patch_line(f, p.directory.as_deref()))
        .collect();
    if shown.len() > 6 {
        rows.push(format!("… and {} more", shown.len() - 6));
    }
    if !rows.is_empty() {
        return rows.join("\n");
    }
    patch_line(&files[0], p.directory.as_deref())
}

fn scroll_task_final(p: &ToolFrame) -> String {
    if p.status == "error" {
        return fail(p);
    }
    let kind = locale::titlecase(
        &input_str(p, "agent")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "general".into()),
    );
    match input_str(p, "description").filter(|s| !s.is_empty()) {
        None => format!("# {kind} Subagent"),
        Some(row) => format!("# {kind} Subagent\n{row}"),
    }
}

fn scroll_question_final(p: &ToolFrame) -> String {
    let q = list(p.input.get("questions"));
    let a = list(p.meta.get("answers"));
    let time = span(p);
    if q.is_empty() {
        return if time.is_empty() {
            "0 questions".into()
        } else {
            format!("0 questions · {time}")
        };
    }
    let mut rows = Vec::new();
    for (i, item) in q.iter().take(4).enumerate() {
        let prompt = item
            .get("question")
            .and_then(|q| q.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("Question {}", i + 1));
        let reply: Vec<String> = list(a.get(i))
            .iter()
            .map(super::super::util::js_string)
            .collect();
        rows.push(format!("? {prompt}"));
        rows.push(format!(
            "  {}",
            if reply.is_empty() {
                "(no answer)".to_string()
            } else {
                reply.join(", ")
            }
        ));
    }
    if q.len() > 4 {
        rows.push(format!("… and {} more", q.len() - 4));
    }
    rows.join("\n")
}

fn scroll_search_start(p: &ToolFrame, kind: &str) -> String {
    let pattern = input_str(p, "pattern").unwrap_or_default();
    let head = if pattern.is_empty() {
        format!("✱ {kind}")
    } else {
        format!("✱ {kind} \"{pattern}\"")
    };
    let dir = input_str(p, "path").unwrap_or_default();
    if dir.is_empty() {
        head
    } else {
        format!("{head} in {}", display_path(p, Some(&dir), false))
    }
}

/// `TOOL_RULES[name].scroll[phase]`: `None` when the rule has no hook for the phase (or no rule exists).
pub(super) fn scroll_hook(name: &str, phase: ToolPhase, p: &ToolFrame) -> Option<String> {
    use ToolPhase::*;
    Some(match (name, phase) {
        (
            "invalid" | "batch" | "write" | "edit" | "patch" | "subagent" | "todowrite"
            | "question",
            Start,
        ) => String::new(),
        ("shell", Start) => scroll_bash_start(p),
        ("shell", Progress) => scroll_bash_progress(p),
        ("shell", Final) => scroll_shell_final(p),
        ("patch", Final) => scroll_patch_final(p),
        ("subagent", Final) => scroll_task_final(p),
        ("question", Final) => scroll_question_final(p),
        ("read", Start) => {
            let file = display_path(p, input_str(p, "path").as_deref(), false);
            let extra = primitive_input_summary(&p.input, &["path"]);
            format!(
                "→ Read {file}{}",
                if extra.is_empty() {
                    String::new()
                } else {
                    format!(" {extra}")
                }
            )
            .trim()
            .to_string()
        }
        ("glob", Start) => scroll_search_start(p, "Glob"),
        ("glob", Final) => {
            let e = tool_error(p);
            if e.is_empty() { fail(p) } else { e }
        }
        ("grep", Start) => scroll_search_start(p, "Grep"),
        ("list", Start) => {
            let dir = text(p.input.get("path"));
            if dir.is_empty() {
                "→ List".into()
            } else {
                format!("→ List {}", display_path(p, Some(&dir), false))
            }
        }
        ("lsp", Start) => format!("→ {}", lsp_title(&p.input, p.directory.as_deref())),
        ("webfetch", Start) => {
            let url = input_str(p, "url").unwrap_or_default();
            if url.is_empty() {
                "% WebFetch".into()
            } else {
                format!("% WebFetch {url}")
            }
        }
        ("websearch", Start) => {
            let title = web_search_provider_label(p.meta.get("provider"));
            let query = input_str(p, "query").unwrap_or_default();
            if query.is_empty() {
                format!("◈ {title}")
            } else {
                format!("◈ {title} \"{query}\"")
            }
        }
        ("skill", Start) => format!(
            "→ Skill \"{}\"",
            p.meta
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| input_str(p, "id"))
                .unwrap_or_default()
        ),
        _ => return None,
    })
}

//! How `run` shows tool calls: canonical names, read/output text, paths relative to the directory,
//! the one-line inline summary per tool, and rendering finished or failed tools.

use serde_json::{Map, Value, json};

use super::ui;

pub fn canonical_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "task" => "subagent",
        "apply_patch" => "patch",
        n => n,
    }
}

/// Read's JSON page envelope: 2.3.0's `text-page`, utf8 `file` and `list-page` shapes and 2.3.1's `text` and
/// `directory` shapes, since stored rows keep whichever shape wrote them.
pub fn read_display_text(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    if let Some(c) = v.get("content").and_then(Value::as_str)
        && (matches!(
            v.get("type").and_then(Value::as_str),
            Some("text-page" | "text")
        ) || v.get("encoding").and_then(Value::as_str) == Some("utf8"))
    {
        return Some(c.to_string());
    }
    let entries = v.get("entries")?.as_array()?;
    Some(
        entries
            .iter()
            .filter_map(|e| {
                e.as_str()
                    .map(String::from)
                    .or_else(|| e.get("path").and_then(Value::as_str).map(String::from))
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// `toolOutputText(name, content)`
pub fn tool_output_text(name: &str, content: Option<&Value>) -> String {
    let Some(items) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let canonical = canonical_tool_name(name);
    if canonical == "shell" {
        return items
            .iter()
            .find(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|i| i.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
    }
    let joined = items
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|i| {
            i.get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
        })
        .collect::<Vec<_>>()
        .join("\n");
    if canonical == "read" {
        return read_display_text(&joined).unwrap_or(joined);
    }
    joined
}

/// `formatPath(input, {base, forwardSlashes})` (POSIX).
pub fn tool_path(input: &str, directory: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let base = std::path::Path::new(directory);
    let abs = if std::path::Path::new(input).is_absolute() {
        normalize(std::path::Path::new(input))
    } else {
        normalize(&base.join(input))
    };
    let base = normalize(base);
    let formatted = match abs.strip_prefix(&base) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => abs.display().to_string(),
    };
    formatted.replace('\\', "/")
}

pub(super) fn normalize(p: &std::path::Path) -> std::path::PathBuf {
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn primitive_summary(input: &Map<String, Value>, omit: &[&str]) -> String {
    let entries: Vec<String> = input
        .iter()
        .filter(|(k, v)| {
            !omit.contains(&k.as_str()) && (v.is_string() || v.is_number() || v.is_boolean())
        })
        .map(|(k, v)| {
            format!(
                "{k}={}",
                v.as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string())
            )
        })
        .collect();
    if entries.is_empty() {
        String::new()
    } else {
        format!("[{}]", entries.join(", "))
    }
}

fn titlecase(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub struct Inline {
    pub icon: String,
    pub title: String,
    pub description: Option<String>,
    pub block: bool,
    pub body: Option<String>,
}

/// `toolInlineInfo(part, directory)` for a completed/error tool (`SessionMessageAssistantTool`).
pub fn tool_inline_info(tool: &Value, directory: &str) -> Inline {
    let raw_name = tool.get("name").and_then(Value::as_str).unwrap_or("tool");
    let name = canonical_tool_name(raw_name);
    let state = tool.get("state").cloned().unwrap_or(Value::Null);
    let status = state.get("status").and_then(Value::as_str).unwrap_or("");
    let mut input = state
        .get("input")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let raw_input = input.clone();
    let meta = state
        .get("metadata")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let output = tool_output_text(
        raw_name,
        if status == "completed" || status == "error" {
            state.get("content")
        } else {
            None
        },
    );
    let path = input
        .get("path")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            input
                .get("filePath")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    if ["read", "write", "edit", "lsp"].contains(&name) && !path.is_empty() {
        input.insert("path".into(), json!(path));
    }
    let agent = input
        .get("agent")
        .and_then(Value::as_str)
        .map(String::from)
        .or_else(|| {
            input
                .get("subagent_type")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    if name == "subagent" && !agent.is_empty() {
        input.insert("agent".into(), json!(agent));
    }
    let str_of = |m: &Map<String, Value>, k: &str| {
        m.get(k).and_then(Value::as_str).unwrap_or("").to_string()
    };
    let inline = |icon: &str, title: String| Inline {
        icon: icon.into(),
        title,
        description: None,
        block: false,
        body: None,
    };
    let completed = status == "completed";
    let count = |n: i64| format!("{n} match{}", if n == 1 { "" } else { "es" });
    match name {
        "shell" => Inline {
            icon: "$".into(),
            title: str_of(&input, "command"),
            description: None,
            block: true,
            body: completed.then(|| output.trim().to_string()),
        },
        "write" => Inline {
            icon: "←".into(),
            title: format!("Write {}", tool_path(&str_of(&input, "path"), directory)),
            description: None,
            block: true,
            body: completed.then(|| output.clone()),
        },
        "edit" => {
            let file_patch = meta
                .get("files")
                .and_then(Value::as_array)
                .and_then(|f| f.first())
                .and_then(|f| f.get("patch"))
                .and_then(Value::as_str)
                .map(String::from);
            Inline {
                icon: "←".into(),
                title: format!("Edit {}", tool_path(&str_of(&input, "path"), directory)),
                description: None,
                block: true,
                body: file_patch
                    .or_else(|| meta.get("diff").and_then(Value::as_str).map(String::from)),
            }
        }
        "patch" => {
            let n = meta
                .get("files")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            inline(
                "%",
                if n == 0 {
                    "Patch".into()
                } else {
                    format!("Patch {n} file{}", if n == 1 { "" } else { "s" })
                },
            )
        }
        "batch" => {
            let n = input
                .get("tool_calls")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            Inline {
                icon: "#".into(),
                title: if n > 0 {
                    format!("Batch {n} tool{}", if n == 1 { "" } else { "s" })
                } else {
                    "Batch".into()
                },
                description: None,
                block: true,
                body: completed.then(|| output.clone()),
            }
        }
        "subagent" => {
            let kind = titlecase(if agent.is_empty() { "unknown" } else { &agent });
            let desc = str_of(&input, "description");
            let icon = if status == "error" {
                "✗"
            } else if status == "running" {
                "•"
            } else {
                "✓"
            };
            Inline {
                icon: icon.into(),
                title: if desc.is_empty() {
                    format!("{kind} Subagent")
                } else {
                    desc.clone()
                },
                description: (!desc.is_empty()).then(|| format!("{kind} Agent")),
                block: false,
                body: None,
            }
        }
        "question" => {
            let n = raw_input
                .get("questions")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            inline(
                "→",
                format!("Asked {n} question{}", if n == 1 { "" } else { "s" }),
            )
        }
        "read" => {
            let mut i = inline(
                "→",
                format!("Read {}", tool_path(&str_of(&input, "path"), directory)),
            );
            let d = primitive_summary(&raw_input, &["path"]);
            i.description = (!d.is_empty()).then_some(d);
            i
        }
        "glob" | "grep" => {
            let root = str_of(&input, "path");
            let title = format!(
                "{} \"{}\"",
                if name == "glob" { "Glob" } else { "Grep" },
                str_of(&input, "pattern")
            );
            let suffix = if root.is_empty() {
                String::new()
            } else {
                format!("in {}", tool_path(&root, directory))
            };
            let matches = meta
                .get(if name == "glob" { "count" } else { "matches" })
                .and_then(Value::as_i64);
            let description = match matches {
                None => suffix,
                Some(m) => format!(
                    "{suffix}{}{}",
                    if suffix.is_empty() { "" } else { " · " },
                    count(m)
                ),
            };
            Inline {
                icon: "✱".into(),
                title,
                description: (!description.is_empty()).then_some(description),
                block: false,
                body: None,
            }
        }
        "list" => {
            let dir = str_of(&input, "path");
            inline(
                "→",
                if dir.is_empty() {
                    "List".into()
                } else {
                    format!("List {}", tool_path(&dir, directory))
                },
            )
        }
        "lsp" => {
            let op = Some(str_of(&input, "operation"))
                .filter(|o| !o.is_empty())
                .unwrap_or_else(|| "request".into());
            let file = tool_path(&str_of(&input, "path"), directory);
            let pos = match (
                input.get("line").and_then(Value::as_i64),
                input.get("character").and_then(Value::as_i64),
            ) {
                (Some(l), Some(c)) => format!(":{l}:{c}"),
                _ => String::new(),
            };
            inline(
                "→",
                if file.is_empty() {
                    format!("LSP {op}")
                } else {
                    format!("LSP {op} {file}{pos}")
                },
            )
        }
        "webfetch" => {
            let url = str_of(&input, "url");
            inline(
                "%",
                if url.is_empty() {
                    "WebFetch".into()
                } else {
                    format!("WebFetch {url}")
                },
            )
        }
        "websearch" => {
            let provider = meta.get("provider").and_then(Value::as_str).unwrap_or("");
            let label = match provider {
                "" => "Web Search".to_string(),
                "opencode" => "Web Search via OpenCode".into(),
                p => format!("Web Search via {}{}", p[..1].to_uppercase(), &p[1..]),
            };
            let q = str_of(&input, "query");
            inline(
                "◈",
                if q.is_empty() {
                    label
                } else {
                    format!("{label} \"{q}\"")
                },
            )
        }
        "skill" => {
            let n = meta
                .get("name")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| str_of(&input, "id"));
            inline("→", format!("Skill \"{n}\""))
        }
        "invalid" => Inline {
            icon: "✗".into(),
            title: "Invalid Tool".into(),
            description: None,
            block: true,
            body: completed.then(|| output.clone()),
        },
        _ => {
            let title = if input.is_empty() {
                "Unknown".to_string()
            } else {
                Value::Object(input.clone()).to_string()
            };
            inline("⚙", format!("{name} {title}"))
        }
    }
}

pub(super) fn render_tool(tool: &Value, directory: &str) {
    let info = tool_inline_info(tool, directory);
    if info.block {
        ui::empty();
        ui::println(&[
            &format!("{}{}", ui::TEXT_NORMAL, info.icon),
            &format!("{}{}", ui::TEXT_NORMAL, info.title),
        ]);
        if let Some(body) = info.body.filter(|b| !b.trim().is_empty()) {
            ui::println(&[&body]);
        }
        ui::empty();
        return;
    }
    let desc = info
        .description
        .map(|d| format!("{}{d}{}", ui::TEXT_DIM, ui::TEXT_NORMAL))
        .unwrap_or_default();
    ui::println(&[
        &format!("{}{}", ui::TEXT_NORMAL, info.icon),
        &format!("{}{}", ui::TEXT_NORMAL, info.title),
        &desc,
    ]);
}

pub(super) fn render_tool_error(tool: &Value, directory: &str) {
    let info = tool_inline_info(tool, directory);
    ui::println(&[
        &format!("{}✗", ui::TEXT_NORMAL),
        &format!("{}{} failed", ui::TEXT_NORMAL, info.title),
    ]);
}

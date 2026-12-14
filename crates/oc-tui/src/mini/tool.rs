//! Per-tool display rules (`src/mini/tool.ts`): visibility policy, inline summaries, scrollback text for
//! start/progress/final entries and structured snapshots.

use super::types::*;
use super::util::{
    canonical_tool_name, dict, finite_number, format_path, home_dir, primitive_input_summary, text,
    web_search_provider_label,
};
use crate::util::locale;
use crate::util::todo::{Todo, parse_todos, todo_marker};
use serde_json::{Map, Value};

mod body;
mod inline;
mod normalize;
mod scroll;
mod snapshot;

pub use body::{tool_entry_body, tool_filetype};
pub use inline::tool_path;
use inline::{
    display_path, fail, fallback_final, fallback_inline, fallback_start, input_str, list,
    lsp_title, patch_line, patch_title, run_inline, span, tool_error,
};
use normalize::{normalize_input, normalize_metadata};
pub use normalize::{normalize_tool, tool_display_content};
use scroll::{scroll_hook, trim_newlines};
use snapshot::snap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Snap {
    Code,
    Diff,
    Structured,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolView {
    pub output: bool,
    pub final_: bool,
    pub snap: Option<Snap>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffItem {
    pub title: String,
    pub diff: String,
    pub file: Option<String>,
    pub deletions: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ToolSnapshot {
    Code {
        title: String,
        content: String,
        file: Option<String>,
    },
    Diff {
        items: Vec<DiffItem>,
    },
    Task {
        title: String,
        rows: Vec<String>,
        tail: String,
    },
    Todo {
        items: Vec<Todo>,
    },
    Question {
        items: Vec<(String, String)>,
        tail: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum EntryBody {
    None,
    Text(String),
    Code {
        content: String,
        filetype: Option<String>,
    },
    Markdown(String),
    Structured(ToolSnapshot),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ToolInline {
    pub icon: String,
    pub title: String,
    pub description: Option<String>,
    pub block: bool,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ToolFrame {
    pub directory: Option<String>,
    pub raw: String,
    pub name: String,
    pub input: Map<String, Value>,
    pub meta: Map<String, Value>,
    pub state: Map<String, Value>,
    pub status: String,
    pub error: String,
    pub output: String,
    pub start: Option<i64>,
    pub end: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolPhase {
    Start,
    Progress,
    Final,
}

impl From<Phase> for ToolPhase {
    fn from(p: Phase) -> Self {
        match p {
            Phase::Start => ToolPhase::Start,
            Phase::Progress => ToolPhase::Progress,
            Phase::Final => ToolPhase::Final,
        }
    }
}

/// `toolOutputText(name, content)`.
pub fn tool_output_text(name: &str, content: &[Value]) -> String {
    // V2 shell content appends model-only status after the user-visible command output.
    if canonical_tool_name(name) == "shell" {
        return content
            .iter()
            .find(|c| c.get("type").and_then(|t| t.as_str()) == Some("text"))
            .and_then(|c| c.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string();
    }
    let joined = content
        .iter()
        .filter(|c| c.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|c| {
            c.get("text")
                .and_then(|t| t.as_str())
                .filter(|t| !t.is_empty())
        })
        .collect::<Vec<_>>()
        .join("\n");
    if canonical_tool_name(name) == "read" {
        return read_display_text(&joined).unwrap_or(joined);
    }
    joined
}

/// `readDisplayText`: unwrap Read's JSON page envelope. Besides upstream's 2.3.0 shapes (`text-page`, a utf8 `file`,
/// `list-page` entries), this reads 2.3.1's `text` content and `directory` names, so old and new rows both render.
pub fn read_display_text(text: &str) -> Option<String> {
    if !text.starts_with('{') {
        return None;
    }
    let parsed: Value = serde_json::from_str(text).ok()?;
    let envelope = dict(Some(&parsed));
    if let Some(Value::String(content)) = envelope.get("content")
        && (matches!(
            envelope.get("type").and_then(|t| t.as_str()),
            Some("text-page" | "text")
        ) || envelope.get("encoding").and_then(|t| t.as_str()) == Some("utf8"))
    {
        return Some(content.clone());
    }
    let entries = envelope.get("entries")?.as_array()?;
    Some(
        entries
            .iter()
            .filter_map(|e| match e {
                Value::String(s) => Some(s.clone()),
                other => other
                    .get("path")
                    .and_then(|p| p.as_str())
                    .map(|s| s.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

const KNOWN: [&str; 17] = [
    "invalid",
    "shell",
    "write",
    "edit",
    "patch",
    "batch",
    "subagent",
    "todowrite",
    "question",
    "read",
    "glob",
    "grep",
    "list",
    "lsp",
    "webfetch",
    "websearch",
    "skill",
];

fn rule_exists(name: &str) -> bool {
    KNOWN.contains(&name)
}

/// `toolView(name)`.
pub fn tool_view(name: Option<&str>) -> ToolView {
    let name = name.map(canonical_tool_name);
    let v = |output, final_, snap| ToolView {
        output,
        final_,
        snap,
    };
    match name {
        Some("invalid" | "shell" | "batch") => v(true, false, None),
        Some("write") => v(false, true, Some(Snap::Code)),
        Some("edit" | "patch") => v(false, true, Some(Snap::Diff)),
        Some("subagent" | "todowrite" | "question") => v(false, true, Some(Snap::Structured)),
        Some("read" | "glob" | "grep" | "list" | "lsp" | "webfetch" | "websearch" | "skill") => {
            v(false, false, None)
        }
        _ => v(true, true, None),
    }
}

/// `toolStructuredFinal(commit)`.
pub fn tool_structured_final(commit: &StreamCommit) -> bool {
    let state = commit
        .tool_state
        .map(|s| s.as_str())
        .or_else(|| commit.part.as_ref().map(|p| p.status.as_str()));
    commit.kind == EntryKind::Tool
        && commit.phase == Phase::Final
        && state == Some("completed")
        && tool_view(
            commit
                .tool
                .as_deref()
                .or(commit.part.as_ref().map(|p| p.name.as_str())),
        )
        .snap
        .is_some()
}

fn frame(part: &ToolPart, directory: Option<&str>) -> ToolFrame {
    let tool = normalize_tool(part);
    if tool.status == ToolStatus::Streaming {
        return ToolFrame {
            directory: directory.map(|s| s.to_string()),
            raw: tool.input.as_str().unwrap_or_default().to_string(),
            name: tool.name.clone(),
            input: Map::new(),
            meta: Map::new(),
            state: tool.state_dict(),
            status: tool.status.as_str().into(),
            error: String::new(),
            output: String::new(),
            start: Some(tool.created),
            end: None,
        };
    }
    let output = tool_output_text(&tool.name, tool_display_content(&tool));
    ToolFrame {
        directory: directory.map(|s| s.to_string()),
        raw: output.clone(),
        name: tool.name.clone(),
        input: normalize_input(&tool.name, &tool.input),
        meta: normalize_metadata(&tool.name, &tool.metadata),
        state: tool.state_dict(),
        status: tool.status.as_str().into(),
        error: if tool.status == ToolStatus::Error {
            tool.error_message()
        } else {
            String::new()
        },
        output,
        start: Some(tool.ran.unwrap_or(tool.created)),
        end: tool.completed,
    }
}

/// `toolFrame(commit, raw)`.
pub fn tool_frame(commit: &StreamCommit, raw: &str) -> ToolFrame {
    let current = commit
        .part
        .as_ref()
        .map(|p| frame(p, commit.directory.as_deref()));
    ToolFrame {
        directory: commit.directory.clone(),
        raw: raw.to_string(),
        name: canonical_tool_name(
            commit
                .tool
                .as_deref()
                .filter(|t| !t.is_empty())
                .or(current.as_ref().map(|c| c.name.as_str()))
                .unwrap_or("tool"),
        )
        .to_string(),
        input: current
            .as_ref()
            .map(|c| c.input.clone())
            .unwrap_or_default(),
        meta: current.as_ref().map(|c| c.meta.clone()).unwrap_or_default(),
        state: current
            .as_ref()
            .map(|c| c.state.clone())
            .unwrap_or_default(),
        status: commit
            .tool_state
            .map(|s| s.as_str().to_string())
            .or(current.as_ref().map(|c| c.status.clone()))
            .unwrap_or_default(),
        error: commit
            .tool_error
            .clone()
            .or(current.as_ref().map(|c| c.error.clone()))
            .unwrap_or_default()
            .trim()
            .to_string(),
        output: current
            .as_ref()
            .map(|c| c.output.clone())
            .unwrap_or_else(|| raw.to_string()),
        start: current.as_ref().and_then(|c| c.start),
        end: current.as_ref().and_then(|c| c.end),
    }
}

/// `toolInlineInfo(part, directory)`.
pub fn tool_inline_info(part: &ToolPart, directory: Option<&str>) -> ToolInline {
    let ctx = frame(part, directory);
    run_inline(&ctx.name.clone(), &ctx).unwrap_or_else(|| fallback_inline(&ctx))
}

/// `toolScroll(phase, ctx)`.
pub fn tool_scroll(phase: ToolPhase, ctx: &ToolFrame) -> String {
    if let Some(v) = scroll_hook(&ctx.name, phase, ctx) {
        return v;
    }
    match phase {
        ToolPhase::Start => fallback_start(ctx),
        ToolPhase::Progress => ctx.raw.clone(),
        ToolPhase::Final => fallback_final(ctx),
    }
}

#[cfg(test)]
mod tests;

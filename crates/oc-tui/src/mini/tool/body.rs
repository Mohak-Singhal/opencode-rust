//! Scrollback entry bodies for finished tools.

use super::scroll::trim_newlines;
use super::snapshot::snap;
use super::{
    EntryBody, ToolPhase, rule_exists, tool_frame, tool_scroll, tool_structured_final, tool_view,
};
use crate::mini::types::{Phase, StreamCommit, ToolStateKind};
use crate::util::locale;
use serde_json::{Map, Value};

fn text_body(content: String) -> Option<EntryBody> {
    if content.is_empty() {
        None
    } else {
        Some(EntryBody::Text(content))
    }
}

const STRUCTURED_FALLBACK_LENGTH: usize = 4096;

fn structured_fallback(value: &Map<String, Value>) -> Option<EntryBody> {
    if value.is_empty() {
        return None;
    }
    let content = serde_json::to_string_pretty(&Value::Object(value.clone())).ok()?;
    let suffix = "\n… [truncated]";
    let units: Vec<u16> = content.encode_utf16().collect();
    let content = if units.len() <= STRUCTURED_FALLBACK_LENGTH {
        content
    } else {
        String::from_utf16_lossy(
            &units[..STRUCTURED_FALLBACK_LENGTH - suffix.encode_utf16().count()],
        ) + suffix
    };
    Some(EntryBody::Code {
        content,
        filetype: Some("json".into()),
    })
}

fn shell_output(command: &str, raw: &str) -> Option<String> {
    let stripped = locale::strip_ansi(raw);
    let body = trim_newlines(&stripped);
    if body.is_empty() {
        return None;
    }
    if command.is_empty() {
        return Some(body.to_string());
    }
    Some(format!("\n{body}"))
}

fn task_result(output: &str) -> Option<String> {
    if output.trim().is_empty() {
        return None;
    }
    let re = regex::Regex::new(r"<task_result>\s*([\s\S]*?)\s*</task_result>")
        .expect("constant regex pattern is valid");
    if let Some(m) = re.captures(output) {
        let v = m[1].trim().to_string();
        return if v.is_empty() { None } else { Some(v) };
    }
    let next = output
        .split('\n')
        .filter(|l| !l.starts_with("task_id:"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    if next.is_empty() { None } else { Some(next) }
}

/// `toolEntryBody(commit, raw, options)`.
pub fn tool_entry_body(
    commit: &StreamCommit,
    raw: &str,
    shell_output_opt: Option<bool>,
) -> Option<EntryBody> {
    if let Some(command) = &commit.shell {
        return match commit.phase {
            Phase::Start => text_body(format!("$ {command}")),
            Phase::Progress => text_body(shell_output(command, raw).unwrap_or_default()),
            Phase::Final => {
                if commit.tool_state == Some(ToolStateKind::Error) {
                    let ctx = tool_frame(commit, raw);
                    return text_body(tool_scroll(ToolPhase::Final, &ctx));
                }
                None
            }
        };
    }
    let ctx = tool_frame(commit, raw);
    let view = tool_view(Some(&ctx.name));
    if ctx.name == "shell" && commit.phase == Phase::Progress && shell_output_opt == Some(false) {
        return None;
    }
    if ctx.name == "subagent" {
        if commit.phase == Phase::Start {
            return None;
        }
        if commit.phase == Phase::Final
            && ctx.status == "completed"
            && ctx.meta.get("status").and_then(Value::as_str) != Some("running")
            && let Some(result) = task_result(&ctx.output)
        {
            return Some(EntryBody::Markdown(result));
        }
    }
    if commit.phase == Phase::Progress && !view.output {
        return None;
    }
    if commit.phase == Phase::Final {
        if ctx.status == "error" {
            return text_body(tool_scroll(ToolPhase::Final, &ctx));
        }
        if !view.final_ {
            return None;
        }
        if !ctx.status.is_empty() && ctx.status != "completed" {
            return text_body(ctx.raw.trim().to_string());
        }
        if tool_structured_final(commit) {
            return snap(&ctx.name, &ctx)
                .map(EntryBody::Structured)
                .or_else(|| text_body(tool_scroll(ToolPhase::Final, &ctx)));
        }
        if !rule_exists(&ctx.name) && ctx.output.trim().is_empty() {
            return structured_fallback(&ctx.meta)
                .or_else(|| text_body(tool_scroll(ToolPhase::Final, &ctx)));
        }
    }
    text_body(tool_scroll(commit.phase.into(), &ctx))
}

/// `toolFiletype(input)`.
pub fn tool_filetype(input: Option<&str>) -> Option<String> {
    let input = input.filter(|s| !s.is_empty())?;
    let lang = super::super::util::language_extension(super::super::util::extname(input))?;
    if ["typescriptreact", "javascriptreact", "javascript"].contains(&lang) {
        return Some("typescript".into());
    }
    Some(lang.to_string())
}

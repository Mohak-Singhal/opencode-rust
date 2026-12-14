//! Render tool calls, shell output, and file changes.

use super::rows::canonical_tool;
use super::{RCtx, inline_row, pad, s};
use crate::api::types::{Message, ToolPart};
use crate::theme::color::Rgba;
use crate::ui::text::{Click, SLine, Seg, Wrap, clip, wrap};
use crate::util::locale;
use crate::util::locale::width as sw;
use serde_json::Value;

mod collapse;
mod files;
mod inline;
mod patches;
mod shell;

pub use collapse::{collapse_shell, collapse_tool_output};
use patches::patched_files;
pub(super) use patches::script_changes;
#[cfg(test)]
pub(super) use patches::{PatchFile, change_counts};
pub(super) use shell::shell_display;

pub(super) fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

fn num_of(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64()).filter(|n| n.is_finite())
}

fn primitive_summary(input: &Value) -> String {
    let Some(o) = input.as_object() else {
        return String::new();
    };
    let entries: Vec<String> = o
        .iter()
        .filter_map(|(k, v)| match v {
            Value::String(s) => Some(format!("{k}={s}")),
            Value::Number(n) => Some(format!("{k}={n}")),
            Value::Bool(b) => Some(format!("{k}={b}")),
            _ => None,
        })
        .collect();
    if entries.is_empty() {
        String::new()
    } else {
        format!("[{}]", entries.join(", "))
    }
}

pub fn tool_output(t: &ToolPart) -> Option<String> {
    if t.state.status == "streaming" || t.state.status == "running" {
        return if t.state.status == "streaming" {
            None
        } else {
            Some(String::new())
        };
    }
    Some(
        t.state
            .content
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|c| {
                if c.kind == "text" {
                    c.text.clone().unwrap_or_default()
                } else {
                    c.name.clone().or(c.uri.clone()).unwrap_or_default()
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// `stoppedShell` (2.3.0): a call the user stopped fails with its output followed by a notice, which its metadata
/// names. Its output shows like a finished call's and only the notice as the error. A plugin that rewrote the error
/// gets it shown as is. Returns `(output, notice)`.
pub(super) fn stopped_shell(t: &ToolPart, metadata: &Value) -> Option<(String, String)> {
    if t.state.status != "error" || metadata.get("interrupted") != Some(&Value::Bool(true)) {
        return None;
    }
    let notice = str_of(metadata, "notice").filter(|n| !n.is_empty())?;
    let message = &t.state.error.as_ref()?.message;
    let output = message.strip_suffix(notice)?;
    Some((
        output.trim_end_matches('\n').to_string(),
        notice.to_string(),
    ))
}

fn tool_error(t: &ToolPart) -> Option<String> {
    if t.state.status == "error" {
        t.state
            .error
            .as_ref()
            .map(|e| locale::strip_ansi(&e.message))
    } else {
        None
    }
}

fn is_denied(e: &str) -> bool {
    e.contains("QuestionRejectedError")
        || e.contains("rejected permission")
        || e.contains("specified a rule")
        || e.contains("user dismissed")
}

/// Render an inline tool with the shared InlineTool color/error rules.
#[allow(clippy::too_many_arguments)]
fn inline_tool(
    ctx: &RCtx,
    t: &ToolPart,
    icon: &str,
    pending: &str,
    complete: bool,
    spinner: bool,
    label: Vec<Seg>,
    explicit: Option<Rgba>,
    on_click: Option<Click>,
    status: Option<Seg>,
) -> Vec<SLine> {
    let th = ctx.t();
    let error = tool_error(t);
    let denied = error.as_deref().is_some_and(is_denied);
    let failed = error.is_some() && !denied;
    let permission = ctx.permission_tool == Some(t.id.as_str());
    let color = explicit.unwrap_or(if permission {
        th.text.feedback.warning.base
    } else if failed {
        th.text.feedback.error.base
    } else {
        th.text.muted
    });
    let expanded = ctx.is_expanded(&format!("error:{}", t.id), false);
    let click = if failed {
        Some(Click::ToggleError(t.id.clone()))
    } else {
        on_click
    };
    let label = if failed && !complete {
        vec![s(error.clone().unwrap_or_default(), color)]
    } else {
        label
    };
    inline_row(
        ctx,
        icon,
        color,
        complete,
        failed,
        denied,
        spinner,
        pending,
        label,
        status,
        error.as_deref().map(|e| (e, expanded)),
        click,
    )
}

/// The parsed input, metadata and output of one tool call, shared by the per-tool renderers.
struct Call<'a> {
    t: &'a ToolPart,
    input: Value,
    meta: Value,
    output: Option<String>,
    name: &'a str,
    status: &'a str,
}

impl<'a> Call<'a> {
    fn new(t: &'a ToolPart) -> Self {
        let input = if t.state.input.is_object() {
            t.state.input.clone()
        } else {
            Value::Object(Default::default())
        };
        let meta = if t.state.status == "streaming" {
            Value::Null
        } else {
            t.state.metadata.clone().unwrap_or(Value::Null)
        };
        let output = tool_output(t);
        let name = canonical_tool(&t.name);
        let status = t.state.status.as_str();
        Call {
            t,
            input,
            meta,
            output,
            name,
            status,
        }
    }
}

pub(super) fn render_tool(ctx: &RCtx, msg: &Message, t: &ToolPart) -> Vec<SLine> {
    let call = Call::new(t);
    let c = &call;
    match call.name {
        "shell" => render_shell(ctx, c),
        "glob" | "grep" => inline::render_search(ctx, c),
        "read" => inline::render_read(ctx, c),
        "webfetch" => inline::render_webfetch(ctx, c),
        "websearch" => inline::render_websearch(ctx, c),
        "write" => files::render_write(ctx, c),
        "edit" => files::render_edit(ctx, c),
        "patch" => files::render_patch(ctx, c),
        "subagent" => inline::render_subagent(ctx, c),
        "execute" => render_execute(ctx, msg, c),
        "question" => inline::render_question(ctx, c),
        "todowrite" => inline::render_todowrite(ctx, c),
        "skill" => inline::render_skill(ctx, c),
        _ => render_generic(ctx, c),
    }
}

fn render_shell(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let (t, meta, status) = (c.t, &c.meta, c.status);
    let shell_id = str_of(meta, "shellID");
    let background = status == "completed" && str_of(meta, "status") == Some("running");
    let stopped = stopped_shell(t, meta);
    let output = match &stopped {
        Some((output, _)) => Some(output.as_str()),
        None if shell_id.is_some() => None,
        None => c.output.as_deref(),
    };
    shell_display(
        ctx,
        &t.id,
        Some(t),
        shell_id,
        str_of(&c.input, "command"),
        str_of(&c.input, "workdir"),
        status,
        background,
        output,
        stopped.as_ref().map(|(_, notice)| notice.clone()),
    )
}

fn render_execute(ctx: &RCtx, msg: &Message, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (t, meta, status) = (c.t, &c.meta, c.status);
    let loading = status == "streaming" || status == "running";
    let runtime_error = meta.get("error") == Some(&Value::Bool(true)) || status == "error";
    let icon = if runtime_error {
        "✗"
    } else if status == "completed" {
        "✓"
    } else {
        "│"
    };
    let color = if runtime_error {
        Some(th.text.feedback.error.base)
    } else {
        None
    };
    let click = Some(Click::Execute(msg.id.clone(), t.id.clone()));
    let mut out = inline_tool(
        ctx,
        t,
        icon,
        "execute",
        true,
        loading,
        vec![s("execute", th.text.muted)],
        color,
        click.clone(),
        None,
    );
    if let Some(calls) = meta.get("toolCalls").and_then(|c| c.as_array()) {
        out.extend(calls.iter().filter_map(|call| execute_call_row(ctx, call)));
    }
    if runtime_error {
        execute_error_preview(ctx, c.output.as_deref(), &mut out);
    }
    // The files the script changed, one block each below the call (2.4.1, #65002/#65247).
    let files = script_changes(meta);
    if !files.is_empty() {
        out.push(SLine::blank());
        out.extend(patched_files(ctx, &files, None));
    }
    out
}

/// One `› tool args` row for a nested call of an `execute` script, if it has started.
fn execute_call_row(ctx: &RCtx, call: &Value) -> Option<SLine> {
    let th = ctx.t();
    let tool = str_of(call, "tool")?;
    let st = str_of(call, "status").unwrap_or("");
    if !matches!(st, "running" | "completed" | "error") {
        return None;
    }
    let c = if st == "error" {
        th.text.feedback.error.base
    } else {
        th.text.muted
    };
    let args = primitive_summary(call.get("input").unwrap_or(&Value::Null))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = if args.is_empty() {
        tool.to_string()
    } else {
        format!("{tool} {args}")
    };
    let line = vec![
        pad(3),
        s(format!("{:<2}", if st == "error" { "✗" } else { "›" }), c),
        s(text, c),
    ];
    Some(SLine::new(clip(&line, ctx.width)))
}

/// The collapsed output of a failed `execute` script, in the error color.
fn execute_error_preview(ctx: &RCtx, output: Option<&str>, out: &mut Vec<SLine>) {
    let th = ctx.t();
    let o = locale::strip_ansi(output.unwrap_or("").trim());
    if o.is_empty() {
        return;
    }
    let (preview, _) = collapse_tool_output(&o, 4, 4 * 20usize.max(ctx.width.saturating_sub(6)));
    for (i, l) in preview.split('\n').enumerate() {
        out.push(SLine::new(vec![
            pad(6),
            s(
                format!("{}{l}", if i == 0 { "↳ " } else { "  " }),
                th.text.feedback.error.base,
            ),
        ]));
    }
}

/// Any other tool: a row of its primitive arguments that expands to every argument and the output.
fn render_generic(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (t, input, status) = (c.t, &c.input, c.status);
    let loading = status == "streaming" || status == "running";
    let out_s = locale::strip_ansi(c.output.clone().unwrap_or_default().trim());
    let entries: Vec<(String, Value)> = input
        .as_object()
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let expandable = !entries.is_empty() || !out_s.is_empty();
    let key = format!("tool:{}", t.id);
    let expanded = ctx.is_expanded(&key, false);
    let args = primitive_summary(input)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let label = if args.is_empty() {
        t.name.clone()
    } else {
        format!("{} {args}", t.name)
    };
    let click = if expandable {
        Some(Click::ToggleTool(key))
    } else {
        None
    };
    let mut out = inline_tool(
        ctx,
        t,
        if status == "error" { "✗" } else { "✓" },
        &t.name,
        status == "completed",
        loading,
        vec![s(label, th.text.muted)],
        None,
        click,
        None,
    );
    if expanded {
        generic_fields(ctx, &entries, &out_s, &mut out);
    }
    out
}

/// The expanded `key: value` rows of a generic tool, its output last.
fn generic_fields(ctx: &RCtx, entries: &[(String, Value)], out_s: &str, out: &mut Vec<SLine>) {
    let th = ctx.t();
    let inner = ctx.width.saturating_sub(5).max(1);
    let mut kv = entries.to_vec();
    if !out_s.is_empty() {
        kv.push(("output".into(), Value::String(out_s.to_string())));
    }
    for (k, v) in kv {
        let val = match &v {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).unwrap_or_default(),
        };
        let key = format!("{k}: ");
        let kw = sw(&key);
        for (i, l) in wrap(
            &[s(val, th.text.base)],
            inner.saturating_sub(kw).max(1),
            Wrap::Word,
        )
        .into_iter()
        .enumerate()
        {
            let p = if i == 0 {
                vec![pad(5), s(&key, th.text.muted)]
            } else {
                vec![pad(5 + kw)]
            };
            out.push(SLine::new(l).prefixed(&p));
        }
    }
}

//! Renderers for tools shown mostly as one inline row: search, read, web, subagent, question, todo, skill.

use super::{Call, inline_tool, num_of, str_of, tool_error};
use crate::ui::text::{Click, SLine, Wrap, wrap};
use crate::ui::transcript::{
    RCtx, block, block_inner, pad, s, subagent_model_label, titlecase_first,
};
use crate::util::locale::titlecase;
use serde_json::Value;

/// `glob` and `grep`.
pub(super) fn render_search(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (name, input, meta) = (c.name, &c.input, &c.meta);
    let pattern = str_of(input, "pattern");
    let mut label = format!(
        "{} \"{}\" ",
        if name == "glob" { "Glob" } else { "Grep" },
        pattern.unwrap_or("")
    );
    if let Some(p) = str_of(input, "path") {
        label.push_str(&format!("in {} ", ctx.path(p)));
    }
    let count =
        num_of(meta, if name == "glob" { "count" } else { "matches" }).filter(|n| *n != 0.0);
    if let Some(n) = count {
        label.push_str(&format!(
            "({} {})",
            n as i64,
            if n == 1.0 { "match" } else { "matches" }
        ));
    }
    let pending = if name == "glob" {
        "Finding files…"
    } else {
        "Searching content…"
    };
    inline_tool(
        ctx,
        c.t,
        "✱",
        pending,
        pattern.is_some(),
        false,
        vec![s(label.trim_end(), th.text.muted)],
        None,
        None,
        None,
    )
}

pub(super) fn render_read(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (input, meta, status) = (&c.input, &c.meta, c.status);
    let path = str_of(input, "path");
    let mut label = format!("Read {}", path.map(|p| ctx.path(p)).unwrap_or_default());
    if input.get("offset").is_some() || input.get("limit").is_some() {
        label.push_str(&read_range(input));
    }
    let mut out = inline_tool(
        ctx,
        c.t,
        "→",
        "Reading file…",
        path.is_some(),
        status == "running",
        vec![s(label, th.text.muted)],
        None,
        None,
        None,
    );
    if status == "completed"
        && let Some(loaded) = meta.get("loaded").and_then(|l| l.as_array())
    {
        for p in loaded.iter().filter_map(|p| p.as_str()) {
            out.push(SLine::new(vec![
                pad(6),
                s(format!("↳ Loaded {}", ctx.path(p)), th.text.muted),
            ]));
        }
    }
    out
}

/// The `:offset-end` suffix of a ranged read.
fn read_range(input: &Value) -> String {
    let off = num_of(input, "offset").filter(|n| *n != 0.0).unwrap_or(1.0) as i64;
    let end = if input
        .get("limit")
        .is_some_and(|l| !l.is_null() && l.as_f64() != Some(0.0))
    {
        (off + num_of(input, "limit").unwrap_or(0.0) as i64 - 1).to_string()
    } else {
        String::new()
    };
    format!(":{off}-{end}")
}

pub(super) fn render_webfetch(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let url = str_of(&c.input, "url");
    inline_tool(
        ctx,
        c.t,
        "%",
        "Fetching from the web…",
        url.is_some(),
        false,
        vec![s(format!("WebFetch {}", url.unwrap_or("")), th.text.muted)],
        None,
        None,
        None,
    )
}

pub(super) fn render_websearch(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let query = str_of(&c.input, "query");
    let provider = str_of(&c.meta, "provider").filter(|p| !p.is_empty());
    let label = match provider {
        Some(p) => {
            let name = if p == "opencode" {
                "OpenCode".to_string()
            } else {
                titlecase_first(p)
            };
            format!("Web Search via {name} \"{}\"", query.unwrap_or(""))
        }
        None => format!("Web Search \"{}\"", query.unwrap_or("")),
    };
    inline_tool(
        ctx,
        c.t,
        "◈",
        "Searching web…",
        query.is_some(),
        false,
        vec![s(label, th.text.muted)],
        None,
        None,
        None,
    )
}

pub(super) fn render_subagent(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (input, meta, status) = (&c.input, &c.meta, c.status);
    // A failed continuation may name an unrelated session, such as the parent itself.
    let session = str_of(meta, "sessionID")
        .or(str_of(meta, "sessionId"))
        .or(if status == "error" {
            None
        } else {
            str_of(input, "sessionID")
        })
        .map(|s| s.to_string());
    let description = str_of(input, "description");
    let continuation = str_of(input, "sessionID").is_some();
    let running = status == "running"
        || session
            .as_ref()
            .is_some_and(|id| ctx.running_sessions.contains(id));
    let model = str_of(input, "model").map(|m| subagent_model_label(m, ctx.models));
    let agent = titlecase(
        str_of(input, "agent")
            .or(str_of(input, "subagent_type"))
            .unwrap_or("General"),
    );
    let head = if continuation {
        "Continue subagent".to_string()
    } else {
        format!("{agent} Subagent")
    };
    let label = format!(
        "{head} — {}{}",
        description.unwrap_or("Subagent"),
        model.map(|m| format!(" · {m}")).unwrap_or_default()
    );
    let icon = if running {
        "│"
    } else if continuation {
        "↳"
    } else if status == "completed" {
        "✓"
    } else {
        "│"
    };
    let click = session.map(Click::Navigate);
    inline_tool(
        ctx,
        c.t,
        icon,
        "Delegating…",
        description.is_some(),
        running,
        vec![s(label, th.text.muted)],
        None,
        click,
        None,
    )
}

pub(super) fn render_question(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let questions: Vec<String> = c
        .input
        .get("questions")
        .and_then(|q| q.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|q| str_of(q, "question").map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(ans) = question_answers(&c.meta) {
        let body = question_body(ctx, &questions, &ans);
        block(
            ctx,
            vec![s("# Questions", th.text.muted)],
            body,
            tool_error(c.t).map(|e| (e, th.text.feedback.error.base)),
            None,
        )
    } else {
        let n = questions.len();
        inline_tool(
            ctx,
            c.t,
            "→",
            "Asking questions…",
            n > 0,
            false,
            vec![s(
                format!("Asked {n} question{}", if n != 1 { "s" } else { "" }),
                th.text.muted,
            )],
            None,
            None,
            None,
        )
    }
}

/// The metadata's `answers`: one list of chosen labels per question.
fn question_answers(meta: &Value) -> Option<Vec<Vec<String>>> {
    meta.get("answers").and_then(|a| a.as_array()).map(|a| {
        a.iter()
            .map(|x| {
                x.as_array()
                    .map(|v| {
                        v.iter()
                            .filter_map(|s| s.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .collect()
    })
}

/// Each question followed by its answer, separated by blank lines.
fn question_body(ctx: &RCtx, questions: &[String], ans: &[Vec<String>]) -> Vec<SLine> {
    let th = ctx.t();
    let mut body = Vec::new();
    let inner = block_inner(ctx);
    for (i, q) in questions.iter().enumerate() {
        if i > 0 {
            body.push(SLine::blank());
        }
        body.extend(
            wrap(&[s(q, th.text.muted)], inner, Wrap::Word)
                .into_iter()
                .map(SLine::new),
        );
        let a = ans
            .get(i)
            .filter(|a| !a.is_empty())
            .map(|a| a.join(", "))
            .unwrap_or_else(|| "(no answer)".into());
        body.extend(
            wrap(&[s(a, th.text.base)], inner, Wrap::Word)
                .into_iter()
                .map(SLine::new),
        );
    }
    body
}

/// `TodoWrite`: the list as a "# Todos" block once completed, otherwise an inline row.
pub(super) fn render_todowrite(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (t, status) = (c.t, c.status);
    let todos = crate::util::todo::parse_todos(c.input.get("todos").unwrap_or(&Value::Null));
    if status == "completed" && !todos.is_empty() {
        let header = if ctx.permission_tool == Some(t.id.as_str()) {
            th.text.feedback.warning.base
        } else {
            th.text.muted
        };
        let inner = block_inner(ctx);
        let body = todos
            .iter()
            .flat_map(|todo| crate::util::todo::todo_item(th, todo, inner))
            .collect();
        block(ctx, vec![s("# Todos", header)], body, None, None)
    } else {
        let label = if status == "error" {
            "Todo update failed"
        } else {
            "Cleared todos"
        };
        inline_tool(
            ctx,
            t,
            "⚙",
            "Updating todos…",
            status == "completed" || status == "error",
            false,
            vec![s(label, th.text.muted)],
            None,
            None,
            None,
        )
    }
}

pub(super) fn render_skill(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let name = str_of(&c.meta, "name").or(str_of(&c.input, "id"));
    inline_tool(
        ctx,
        c.t,
        "→",
        "Loading skill…",
        name.is_some(),
        false,
        vec![s(
            format!("Skill \"{}\"", name.unwrap_or("")),
            th.text.muted,
        )],
        None,
        None,
        None,
    )
}

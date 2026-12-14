//! Write, edit and patch tool renderers.

use super::patches::{diagnostics, diff_body, patch_files, patched_files};
use super::{Call, inline_tool, str_of, tool_error};
use crate::ui::highlight::{filetype, highlight};
use crate::ui::text::{SLine, Wrap, wrap};
use crate::ui::transcript::{RCtx, block, path_header, s};
use crate::util::locale;
use serde_json::Value;

pub(super) fn render_write(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (t, input, meta, status) = (c.t, &c.input, &c.meta, c.status);
    let path = str_of(input, "path");
    if status == "completed" {
        let content = str_of(input, "content").unwrap_or("");
        let mut body = numbered_code(ctx, content, path);
        body.extend(diagnostics(ctx, meta, path.unwrap_or("")));
        let header = path_header(
            ctx,
            "# Wrote",
            &ctx.path(path.unwrap_or("")),
            th.text.muted,
            false,
        );
        block(
            ctx,
            header,
            body,
            tool_error(t).map(|e| (e, th.text.feedback.error.base)),
            None,
        )
    } else {
        inline_tool(
            ctx,
            t,
            "←",
            "Preparing write…",
            path.is_some(),
            false,
            vec![s(
                format!("Write {}", ctx.path(path.unwrap_or(""))),
                th.text.muted,
            )],
            None,
            None,
            None,
        )
    }
}

/// The highlighted file content, wrapped, with a line-number gutter.
fn numbered_code(ctx: &RCtx, content: &str, path: Option<&str>) -> Vec<SLine> {
    let th = ctx.t();
    let ft = filetype(path);
    let hl = highlight(content, &ft, ctx.syntax);
    let nw = hl.len().to_string().len().max(3);
    let mut body = Vec::new();
    let code_w = ctx.width.saturating_sub(5 + nw + 1).max(1);
    for (i, l) in hl.into_iter().enumerate() {
        for (k, wl) in wrap(&l, code_w, Wrap::Word).into_iter().enumerate() {
            let n = if k == 0 {
                format!("{:>nw$} ", i + 1)
            } else {
                " ".repeat(nw + 1)
            };
            body.push(SLine::new(wl).prefixed(&[s(n, th.text.muted)]));
        }
    }
    body
}

pub(super) fn render_edit(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let (t, input, meta, status) = (c.t, &c.input, &c.meta, c.status);
    let files = patch_files(meta);
    let path = files
        .first()
        .map(|f| f.path.clone())
        .or(str_of(input, "path").map(|s| s.to_string()));
    let permission = ctx.permission_tool == Some(t.id.as_str());
    let hc = if permission {
        th.text.feedback.warning.base
    } else {
        th.text.muted
    };
    let err = tool_error(t).map(|e| (e, th.text.feedback.error.base));
    if let Some(f) = files.first() {
        let mut body = diff_body(ctx, &f.patch, &f.path);
        body.extend(diagnostics(ctx, meta, str_of(input, "path").unwrap_or("")));
        block(
            ctx,
            path_header(
                ctx,
                "← Edit",
                &ctx.path(path.as_deref().unwrap_or("")),
                hc,
                false,
            ),
            body,
            err,
            None,
        )
    } else {
        let spinner = status == "streaming";
        let header = match str_of(input, "path") {
            Some(p) => path_header(ctx, "← Edit", &ctx.path(p), hc, spinner),
            None => vec![s(
                if spinner {
                    format!("{} Preparing edit…", ctx.spinner())
                } else {
                    "# Preparing edit…".into()
                },
                hc,
            )],
        };
        block(ctx, header, vec![], err, None)
    }
}

pub(super) fn render_patch(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let files = patch_files(&c.meta);
    let err = tool_error(c.t).map(|e| (e, th.text.feedback.error.base));
    if !files.is_empty() {
        return patched_files(ctx, &files, err);
    }
    let applied = applied_resources(&c.meta);
    if !applied.is_empty() {
        return applied_blocks(ctx, &applied);
    }
    pending_patch(ctx, c)
}

/// The `(type, resource)` pairs of the metadata's `applied` list.
fn applied_resources(meta: &Value) -> Vec<(String, String)> {
    meta.get("applied")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    Some((
                        str_of(v, "type")?.to_string(),
                        str_of(v, "resource")?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One block per applied resource, separated by blank lines.
fn applied_blocks(ctx: &RCtx, applied: &[(String, String)]) -> Vec<SLine> {
    let th = ctx.t();
    let mut out = Vec::new();
    for (i, (kind, res)) in applied.iter().enumerate() {
        if i > 0 {
            out.push(SLine::blank());
        }
        let label = match kind.as_str() {
            "add" => "# Created",
            "delete" => "# Deleted",
            _ => "← Patched",
        };
        let c = if kind == "delete" {
            th.diff.text_removed
        } else {
            th.text.muted
        };
        let body = vec![SLine::new(vec![s(
            locale::truncate_file_path(res, ctx.width.saturating_sub(5).max(2)),
            c,
        )])];
        out.extend(block(
            ctx,
            path_header(ctx, label, &ctx.path(res), th.text.muted, false),
            body,
            None,
            None,
        ));
    }
    out
}

/// A patch without file metadata: its header names the target parsed from the patch text.
fn pending_patch(ctx: &RCtx, c: &Call) -> Vec<SLine> {
    let th = ctx.t();
    let status = c.status;
    let re = regex::Regex::new(r"\*\*\* (?:Add|Update|Delete) File: ([^\r\n]+)")
        .expect("constant regex pattern is valid");
    let targets: Vec<String> = str_of(&c.input, "patchText")
        .map(|p| {
            re.captures_iter(p)
                .map(|c| c[1].trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let failed = status == "error";
    let label = if failed { "# Patch failed" } else { "Patching" };
    let hc = if failed {
        th.text.feedback.error.base
    } else {
        th.text.muted
    };
    let spinner = status == "streaming" || status == "running";
    let header = if targets.len() == 1 {
        path_header(ctx, label, &ctx.path(&targets[0]), hc, spinner)
    } else if spinner {
        vec![s(
            format!("{} {}", ctx.spinner(), label.trim_start_matches("# ")),
            th.text.muted,
        )]
    } else {
        vec![s(label, hc)]
    };
    block(
        ctx,
        header,
        vec![],
        tool_error(c.t).map(|e| {
            (
                e,
                if failed {
                    th.text.muted
                } else {
                    th.text.feedback.error.base
                },
            )
        }),
        None,
    )
}

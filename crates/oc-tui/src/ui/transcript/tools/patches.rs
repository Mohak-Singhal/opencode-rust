//! File change rendering: diagnostics, patch file lists, change counts, and diff bodies.

use super::{num_of, str_of};
use crate::theme::color::Rgba;
use crate::ui::diff;
use crate::ui::highlight::filetype;
use crate::ui::text::{SLine, Wrap, wrap};
use crate::ui::transcript::{RCtx, block, block_inner, pad, path_header, s};
use serde_json::Value;

pub(super) fn diagnostics(ctx: &RCtx, meta: &Value, path: &str) -> Vec<SLine> {
    let Some(list) = meta
        .get("diagnostics")
        .and_then(|d| d.get(path))
        .and_then(|d| d.as_array())
    else {
        return vec![];
    };
    list.iter()
        .filter(|d| d.get("severity").and_then(|s| s.as_i64()) == Some(1))
        .filter_map(|d| {
            let line = d.pointer("/range/start/line")?.as_i64()?;
            let ch = d.pointer("/range/start/character")?.as_i64()?;
            let msg = d.get("message")?.as_str()?;
            Some(format!("Error [{}:{}] {msg}", line + 1, ch + 1))
        })
        .take(3)
        .flat_map(|t| {
            wrap(
                &[s(t, ctx.t().text.feedback.error.base)],
                block_inner(ctx),
                Wrap::Word,
            )
            .into_iter()
            .map(SLine::new)
            .collect::<Vec<_>>()
        })
        .collect()
}

#[derive(Clone, Debug)]
pub(in crate::ui::transcript) struct PatchFile {
    pub(in crate::ui::transcript) kind: String,
    pub(in crate::ui::transcript) path: String,
    pub(in crate::ui::transcript) patch: String,
    pub(in crate::ui::transcript) additions: Option<i64>,
    pub(in crate::ui::transcript) deletions: Option<i64>,
}

/// `parseScriptChanges(metadata.files)` (2.4.1, #65002): a Code Mode script's changes, like a patch's files, but a
/// change may have no patch and, where nothing could be derived without reading the file, no counts.
pub(in crate::ui::transcript) fn script_changes(meta: &Value) -> Vec<PatchFile> {
    let Some(arr) = meta.get("files").and_then(|f| f.as_array()) else {
        return vec![];
    };
    arr.iter()
        .filter_map(|f| {
            let kind = match str_of(f, "status") {
                Some("added") => "add",
                Some("deleted") => "delete",
                Some("modified") => "update",
                _ => return None,
            };
            let path = str_of(f, "file").filter(|p| !p.is_empty())?.to_string();
            let count = |key: &str| {
                f.get(key)
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite())
                    .map(|n| n as i64)
            };
            Some(PatchFile {
                kind: kind.into(),
                path,
                patch: str_of(f, "patch").unwrap_or("").to_string(),
                additions: count("additions"),
                deletions: count("deletions"),
            })
        })
        .collect()
}

/// `changeCounts(file)`: the line counts a change shows without its diff (`+2 lines`, `-40 lines`, `+5 -1 lines`);
/// nothing where they are unknown or zero, so the change shows only its path.
pub(in crate::ui::transcript) fn change_counts(
    file: &PatchFile,
) -> Option<(String, String, &'static str)> {
    let additions = file.additions.unwrap_or(0);
    let deletions = file.deletions.unwrap_or(0);
    if additions == 0 && deletions == 0 {
        return None;
    }
    let added = if additions > 0 {
        format!("+{additions}")
    } else {
        String::new()
    };
    let removed = if deletions > 0 {
        format!("-{deletions}")
    } else {
        String::new()
    };
    Some((
        added,
        removed,
        if additions + deletions == 1 {
            " line"
        } else {
            " lines"
        },
    ))
}

/// `PatchedFiles`: one block per changed file with its diff, or its counts when the diff is missing (a deleted file,
/// or a script's change past the size cap).
pub(super) fn patched_files(
    ctx: &RCtx,
    files: &[PatchFile],
    err: Option<(String, Rgba)>,
) -> Vec<SLine> {
    let th = ctx.t();
    let mut out = Vec::new();
    for (i, f) in files.iter().enumerate() {
        if i > 0 {
            out.push(SLine::blank());
        }
        let label = match f.kind.as_str() {
            "add" => "# Created",
            "delete" => "# Deleted",
            _ => "← Patched",
        };
        let body = if f.kind != "delete" && f.patch.contains("@@") {
            diff_body(ctx, &f.patch, &f.path)
        } else {
            match change_counts(f) {
                None => vec![],
                Some((added, removed, unit)) => {
                    let mut spans = Vec::new();
                    if !added.is_empty() {
                        spans.push(s(added.clone(), th.diff.text_added));
                    }
                    if !added.is_empty() && !removed.is_empty() {
                        spans.push(s(" ", th.text.base));
                    }
                    if !removed.is_empty() {
                        spans.push(s(removed, th.diff.text_removed));
                    }
                    spans.push(s(unit, th.text.base));
                    vec![SLine::new(spans)]
                }
            }
        };
        out.extend(block(
            ctx,
            path_header(ctx, label, &ctx.path(&f.path), th.text.muted, false),
            body,
            err.clone(),
            None,
        ));
    }
    out
}

pub(super) fn patch_files(meta: &Value) -> Vec<PatchFile> {
    let Some(arr) = meta.get("files").and_then(|f| f.as_array()) else {
        return vec![];
    };
    arr.iter()
        .filter_map(|f| {
            let status = str_of(f, "status");
            let kind = str_of(f, "type")
                .map(|s| s.to_string())
                .or_else(|| match status {
                    Some("added") => Some("add".into()),
                    Some("deleted") => Some("delete".into()),
                    Some("modified") => Some("update".into()),
                    _ => None,
                })?;
            let path = str_of(f, "file").or(str_of(f, "relativePath"))?.to_string();
            let patch = str_of(f, "patch")?.to_string();
            let additions = num_of(f, "additions")? as i64;
            let deletions = num_of(f, "deletions")? as i64;
            Some(PatchFile {
                kind,
                path,
                patch,
                additions: Some(additions),
                deletions: Some(deletions),
            })
        })
        .collect()
}

pub(super) fn diff_body(ctx: &RCtx, patch: &str, path: &str) -> Vec<SLine> {
    let o = diff::DiffOpts {
        theme: ctx.t(),
        syntax: ctx.syntax,
        filetype: &filetype(Some(path)),
        split: ctx.split_view(),
        wrap: ctx.config.diffs_wrap() != "none",
    };
    // `<box paddingLeft={1} paddingRight={3}>` inside `BlockTool` (border 1 + paddingLeft 2): the diff gets
    // `width - 7` cells; the padding cells show the block's own background (#60614 added the right one).
    diff::render(&diff::parse(patch), ctx.width.saturating_sub(7).max(10), &o)
        .into_iter()
        .map(|l| l.prefixed(&[pad(1)]))
        .collect()
}

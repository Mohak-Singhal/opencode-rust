//! Render tool calls, shell output, and file changes.

use super::*;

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

fn diagnostics(ctx: &RCtx, meta: &Value, path: &str) -> Vec<SLine> {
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
pub(super) struct PatchFile {
    pub(super) kind: String,
    pub(super) path: String,
    pub(super) patch: String,
    pub(super) additions: Option<i64>,
    pub(super) deletions: Option<i64>,
}

/// `parseScriptChanges(metadata.files)` (2.4.1, #65002): a Code Mode script's changes, like a patch's files, but a
/// change may have no patch and, where nothing could be derived without reading the file, no counts.
pub(super) fn script_changes(meta: &Value) -> Vec<PatchFile> {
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
pub(super) fn change_counts(file: &PatchFile) -> Option<(String, String, &'static str)> {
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
fn patched_files(ctx: &RCtx, files: &[PatchFile], err: Option<(String, Rgba)>) -> Vec<SLine> {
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

fn patch_files(meta: &Value) -> Vec<PatchFile> {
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

fn diff_body(ctx: &RCtx, patch: &str, path: &str) -> Vec<SLine> {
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

/// Shell output collapsing (`collapse-tool-output.ts`).
pub fn collapse_tool_output(output: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    let lines: Vec<&str> = output.split('\n').collect();
    if lines.len() <= max_lines && output.chars().count() <= max_chars {
        return (output.to_string(), false);
    }
    let mut visible: Vec<String> = lines
        .iter()
        .take(max_lines)
        .map(|s| s.to_string())
        .collect();
    if lines.len() > max_lines
        && let Some(l) = visible.last_mut()
    {
        l.push('…');
    }
    let preview = visible.join("\n");
    if preview.chars().count() > max_chars {
        let cut: String = preview.chars().take(max_chars.saturating_sub(1)).collect();
        return (format!("{cut}…"), true);
    }
    (preview, true)
}

fn collapse_tail(output: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = output.split('\n').collect();
    if lines.len() <= max_lines && output.chars().count() <= max_chars {
        return output.to_string();
    }
    let count = (lines.len() as isize - (max_lines as isize - 1).max(0)).max(1);
    let label = format!(
        "({count} earlier {})",
        if count == 1 { "line" } else { "lines" }
    );
    if max_lines <= 1 {
        return label;
    }
    let preview: Vec<char> = lines[lines.len().saturating_sub(max_lines - 1)..]
        .join("\n")
        .chars()
        .collect();
    let available = max_chars as isize - label.chars().count() as isize - 1;
    if available <= 0 {
        return label;
    }
    let tail: String = preview[preview.len().saturating_sub(available as usize)..]
        .iter()
        .collect();
    format!("{label}\n{tail}")
}

fn collapse_command(input: &str, max_lines: usize, line_w: usize) -> (String, bool, usize) {
    let mut visible: Vec<&str> = Vec::new();
    let mut lines = 1;
    let mut w = 0;
    let mut overflow = false;
    for g in locale::graphemes(input) {
        if g == "\n" {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            visible.push(g);
            lines += 1;
            w = 0;
            continue;
        }
        let n = sw(g);
        if w + n > line_w {
            if lines >= max_lines {
                overflow = true;
                break;
            }
            lines += 1;
            w = 0;
        }
        visible.push(g);
        w += n;
    }
    if !overflow {
        return (input.to_string(), false, lines);
    }
    if w >= line_w
        && let Some(r) = visible.pop()
        && r != "\n"
    {
        let _ = r;
    }
    (format!("{}…", visible.concat()), true, lines)
}

/// `collapseShellOutput`: returns (input, output, overflow).
pub fn collapse_shell(
    input: &str,
    output: &str,
    max_lines: usize,
    max_chars: usize,
) -> (String, String, bool) {
    if input.is_empty() {
        let (_, of) = collapse_tool_output(output, max_lines, max_chars);
        return (
            String::new(),
            if of {
                collapse_tail(output, max_lines, max_chars)
            } else {
                output.to_string()
            },
            of,
        );
    }
    let cmd_lines = max_lines.min(2);
    let line_chars = (max_chars / max_lines.max(1)).max(1);
    let (cmd, cmd_of, used) = collapse_command(input, cmd_lines, line_chars);
    if output.is_empty() {
        return (cmd, String::new(), cmd_of);
    }
    let lines = max_lines.saturating_sub(used + 1).max(1);
    let chars = max_chars.saturating_sub(cmd.chars().count() + 2).max(1);
    let (_, of) = collapse_tool_output(output, lines, chars);
    (
        cmd,
        if of {
            collapse_tail(output, lines, chars)
        } else {
            output.to_string()
        },
        cmd_of || of,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn shell_display(
    ctx: &RCtx,
    key: &str,
    part: Option<&ToolPart>,
    shell_id: Option<&str>,
    command: Option<&str>,
    workdir: Option<&str>,
    status: &str,
    background: bool,
    output: Option<&str>,
    error: Option<String>,
) -> Vec<SLine> {
    let t = ctx.t();
    let permission = part.is_some_and(|p| ctx.permission_tool == Some(p.id.as_str()));
    let color = if permission {
        t.text.feedback.warning.base
    } else {
        t.text.base
    };
    let bg_running = shell_id.is_some_and(|id| ctx.running_shells.contains(id));
    let running = status == "running" || bg_running;
    let expanded = ctx.is_expanded(&format!("shell:{key}"), false);
    let out_text = if status == "streaming" {
        String::new()
    } else if let Some(id) = shell_id {
        if background && !expanded {
            String::new()
        } else if status == "completed" && output.is_some() {
            locale::strip_ansi(output.unwrap_or("").trim())
        } else {
            locale::strip_ansi(
                ctx.shell_output
                    .get(id)
                    .map(|s| s.as_str())
                    .or(output)
                    .unwrap_or("")
                    .trim(),
            )
        }
    } else {
        locale::strip_ansi(output.unwrap_or("").trim())
    };
    let max_lines = 10;
    let max_chars =
        max_lines * 20usize.max(ctx.width.saturating_sub(8 + if running { 2 } else { 0 }));
    let wd = workdir.map(|w| ctx.path(w));
    let prefix = match wd.as_deref() {
        Some(w) if !w.is_empty() && w != "." => format!("cd {w} && "),
        _ => String::new(),
    };
    let input = command
        .map(|c| format!("{}{prefix}{c}", if running { "" } else { "$ " }))
        .unwrap_or_default();
    let (ci, co, overflow) = collapse_shell(&input, &out_text, max_lines, max_chars);
    let (li, lo) = if expanded {
        (input.clone(), out_text.clone())
    } else {
        (ci, co)
    };
    let inner = block_inner(ctx);
    let mut body: Vec<SLine> = Vec::new();
    match command {
        None => {
            let txt = if running || status == "streaming" {
                format!("{} Writing command…", ctx.spinner())
            } else {
                "Writing command…".into()
            };
            body.push(SLine::new(vec![s(
                txt,
                if running { color } else { t.text.muted },
            )]));
        }
        Some(_) => {
            let mode = if expanded { Wrap::Word } else { Wrap::Char };
            if running {
                let mut lines = wrap(&[s(&li, color)], inner.saturating_sub(2).max(1), mode);
                if !expanded {
                    lines.truncate(2);
                }
                for (i, l) in lines.into_iter().enumerate() {
                    let p = if i == 0 {
                        vec![s(format!("{} ", ctx.spinner()), color)]
                    } else {
                        vec![pad(2)]
                    };
                    body.push(SLine::new(l).prefixed(&p));
                }
            } else {
                let mut lines = wrap(&[s(&li, t.text.base)], inner, mode);
                if !expanded {
                    lines.truncate(2);
                }
                body.extend(lines.into_iter().map(SLine::new));
            }
            if !lo.is_empty() {
                body.push(SLine::blank());
                body.extend(
                    wrap(&[s(&lo, t.text.muted)], inner, Wrap::Word)
                        .into_iter()
                        .map(SLine::new),
                );
            }
        }
    }
    if background {
        body.push(SLine::blank());
        body.push(SLine::new(vec![Seg::new(
            " Background ",
            Style::default()
                .bg(t.dec(t.background.raised.base).tui())
                .fg(t.text.muted.tui()),
        )]));
    }
    let expandable = shell_id.is_some() || overflow;
    let click = if expandable {
        Some(Click::ToggleTool(format!("shell:{key}")))
    } else {
        None
    };
    let err = error
        .or_else(|| part.and_then(tool_error))
        .map(|e| (e, t.text.feedback.error.base));
    block(ctx, vec![], body, err, click)
}

pub(super) fn render_tool(ctx: &RCtx, msg: &Message, t: &ToolPart) -> Vec<SLine> {
    let th = ctx.t();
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
    let _ = msg;
    match name {
        "shell" => {
            let shell_id = str_of(&meta, "shellID");
            let background = status == "completed" && str_of(&meta, "status") == Some("running");
            let stopped = stopped_shell(t, &meta);
            let output = match &stopped {
                Some((output, _)) => Some(output.as_str()),
                None if shell_id.is_some() => None,
                None => output.as_deref(),
            };
            shell_display(
                ctx,
                &t.id,
                Some(t),
                shell_id,
                str_of(&input, "command"),
                str_of(&input, "workdir"),
                status,
                background,
                output,
                stopped.as_ref().map(|(_, notice)| notice.clone()),
            )
        }
        "glob" | "grep" => {
            let pattern = str_of(&input, "pattern");
            let mut label = format!(
                "{} \"{}\" ",
                if name == "glob" { "Glob" } else { "Grep" },
                pattern.unwrap_or("")
            );
            if let Some(p) = str_of(&input, "path") {
                label.push_str(&format!("in {} ", ctx.path(p)));
            }
            let count = num_of(&meta, if name == "glob" { "count" } else { "matches" })
                .filter(|n| *n != 0.0);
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
                t,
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
        "read" => {
            let path = str_of(&input, "path");
            let mut label = format!("Read {}", path.map(|p| ctx.path(p)).unwrap_or_default());
            if input.get("offset").is_some() || input.get("limit").is_some() {
                let off = num_of(&input, "offset")
                    .filter(|n| *n != 0.0)
                    .unwrap_or(1.0) as i64;
                let end = if input
                    .get("limit")
                    .is_some_and(|l| !l.is_null() && l.as_f64() != Some(0.0))
                {
                    (off + num_of(&input, "limit").unwrap_or(0.0) as i64 - 1).to_string()
                } else {
                    String::new()
                };
                label.push_str(&format!(":{off}-{end}"));
            }
            let mut out = inline_tool(
                ctx,
                t,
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
        "webfetch" => {
            let url = str_of(&input, "url");
            inline_tool(
                ctx,
                t,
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
        "websearch" => {
            let query = str_of(&input, "query");
            let provider = str_of(&meta, "provider").filter(|p| !p.is_empty());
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
                t,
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
        "write" => {
            let path = str_of(&input, "path");
            if status == "completed" {
                let content = str_of(&input, "content").unwrap_or("");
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
                body.extend(diagnostics(ctx, &meta, path.unwrap_or("")));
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
        "edit" => {
            let files = patch_files(&meta);
            let path = files
                .first()
                .map(|f| f.path.clone())
                .or(str_of(&input, "path").map(|s| s.to_string()));
            let permission = ctx.permission_tool == Some(t.id.as_str());
            let hc = if permission {
                th.text.feedback.warning.base
            } else {
                th.text.muted
            };
            let err = tool_error(t).map(|e| (e, th.text.feedback.error.base));
            if let Some(f) = files.first() {
                let mut body = diff_body(ctx, &f.patch, &f.path);
                body.extend(diagnostics(
                    ctx,
                    &meta,
                    str_of(&input, "path").unwrap_or(""),
                ));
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
                let header = match str_of(&input, "path") {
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
        "patch" => {
            let files = patch_files(&meta);
            let err = tool_error(t).map(|e| (e, th.text.feedback.error.base));
            if !files.is_empty() {
                return patched_files(ctx, &files, err);
            }
            let applied: Vec<(String, String)> = meta
                .get("applied")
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
                .unwrap_or_default();
            if !applied.is_empty() {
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
                return out;
            }
            let re = regex::Regex::new(r"\*\*\* (?:Add|Update|Delete) File: ([^\r\n]+)").unwrap();
            let targets: Vec<String> = str_of(&input, "patchText")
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
                tool_error(t).map(|e| {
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
        "subagent" => {
            // A failed continuation may name an unrelated session, such as the parent itself.
            let session = str_of(&meta, "sessionID")
                .or(str_of(&meta, "sessionId"))
                .or(if status == "error" {
                    None
                } else {
                    str_of(&input, "sessionID")
                })
                .map(|s| s.to_string());
            let description = str_of(&input, "description");
            let continuation = str_of(&input, "sessionID").is_some();
            let running = status == "running"
                || session
                    .as_ref()
                    .is_some_and(|id| ctx.running_sessions.contains(id));
            let model = str_of(&input, "model").map(|m| subagent_model_label(m, ctx.models));
            let agent = titlecase(
                str_of(&input, "agent")
                    .or(str_of(&input, "subagent_type"))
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
                t,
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
        "execute" => {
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
                for call in calls {
                    let Some(tool) = str_of(call, "tool") else {
                        continue;
                    };
                    let st = str_of(call, "status").unwrap_or("");
                    if !matches!(st, "running" | "completed" | "error") {
                        continue;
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
                    out.push(SLine::new(clip(&line, ctx.width)));
                }
            }
            if runtime_error {
                let o = locale::strip_ansi(output.as_deref().unwrap_or("").trim());
                if !o.is_empty() {
                    let (preview, _) =
                        collapse_tool_output(&o, 4, 4 * 20usize.max(ctx.width.saturating_sub(6)));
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
            }
            // The files the script changed, one block each below the call (2.4.1, #65002/#65247).
            let files = script_changes(&meta);
            if !files.is_empty() {
                out.push(SLine::blank());
                out.extend(patched_files(ctx, &files, None));
            }
            out
        }
        "question" => {
            let questions: Vec<String> = input
                .get("questions")
                .and_then(|q| q.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|q| str_of(q, "question").map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let answers: Option<Vec<Vec<String>>> =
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
                });
            if let Some(ans) = answers {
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
                block(
                    ctx,
                    vec![s("# Questions", th.text.muted)],
                    body,
                    tool_error(t).map(|e| (e, th.text.feedback.error.base)),
                    None,
                )
            } else {
                let n = questions.len();
                inline_tool(
                    ctx,
                    t,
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
        "todowrite" => {
            // `TodoWrite`: the list as a "# Todos" block once completed, otherwise an inline row.
            let todos = crate::util::todo::parse_todos(input.get("todos").unwrap_or(&Value::Null));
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
        "skill" => {
            let name = str_of(&meta, "name").or(str_of(&input, "id"));
            inline_tool(
                ctx,
                t,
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
        _ => {
            let loading = status == "streaming" || status == "running";
            let out_s = locale::strip_ansi(output.clone().unwrap_or_default().trim());
            let entries: Vec<(String, Value)> = input
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let expandable = !entries.is_empty() || !out_s.is_empty();
            let key = format!("tool:{}", t.id);
            let expanded = ctx.is_expanded(&key, false);
            let args = primitive_summary(&input)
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
                let inner = ctx.width.saturating_sub(5).max(1);
                let mut kv = entries.clone();
                if !out_s.is_empty() {
                    kv.push(("output".into(), Value::String(out_s.clone())));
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
            out
        }
    }
}

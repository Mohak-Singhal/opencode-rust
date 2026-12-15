//! Rendering of individual message parts, and the image lists of tools and user messages.

use super::rows::{PartRef, reasoning_content};
use super::tools::render_tool;
use super::{RCtx, pad, s};
use crate::api::types::{Content, FileAttachment, Message, ToolPart};
use crate::theme::color::{Rgba, tint};
use crate::ui::markdown;
use crate::ui::markdown::MdOpts;
use crate::ui::text::SLine;
use crate::util::locale;
use std::collections::{HashMap, HashSet};

pub(super) fn md_lines(ctx: &RCtx, text: &str, width: usize, mono: bool) -> Vec<SLine> {
    let o = MdOpts {
        theme: ctx.t(),
        syntax: if mono {
            ctx.thinking_syntax
        } else {
            ctx.syntax
        },
        conceal: ctx.conceal(),
        fg: if mono {
            ctx.t().text.muted
        } else {
            ctx.t().markdown.text
        },
        mono,
        // Assistant text and compaction summaries (`useSessionLinks`); thinking stays plain.
        links: if mono { None } else { ctx.links },
    };
    markdown::render(text, width, &o)
}

pub fn resolve_part<'a>(m: &'a Message, pid: &str) -> Option<&'a Content> {
    if let Some(c) = m
        .content
        .iter()
        .find(|c| matches!(c, Content::Tool(t) if t.id == pid))
    {
        return Some(c);
    }
    let (kind, n) = pid.split_once(':')?;
    let n: usize = n.parse().ok()?;
    m.content
        .iter()
        .filter(|c| match c {
            Content::Text { .. } => kind == "text",
            Content::Reasoning { .. } => kind == "reasoning",
            _ => false,
        })
        .nth(n)
}

pub(super) fn warn60(ctx: &RCtx) -> Rgba {
    tint(
        ctx.t().background.base,
        ctx.t().text.feedback.warning.base,
        0.6,
    )
}

pub(super) fn render_part(ctx: &RCtx, r: &PartRef) -> Vec<SLine> {
    let Some(m) = ctx.message(&r.message) else {
        return vec![];
    };
    let Some(part) = resolve_part(m, &r.part) else {
        return vec![];
    };
    match part {
        Content::Text { text, .. } => {
            let t = text.trim();
            if t.is_empty() {
                return vec![];
            }
            let mut out: Vec<SLine> = md_lines(ctx, t, ctx.width.saturating_sub(3), false)
                .into_iter()
                .map(|l| l.prefixed(&[pad(3)]))
                .collect();
            // `SessionMedia` under `TextPart`: tiles for the existing videos this text
            // names (found by the reply existence checks), once the reply has finished.
            if ctx.image_height > 0 {
                let ordinal = r
                    .part
                    .strip_prefix("text:")
                    .and_then(|n| n.parse::<usize>().ok());
                if let Some(ordinal) = ordinal {
                    let prefix = format!("{}:text:{ordinal}:", m.id);
                    let uris: Vec<String> = ctx
                        .reply_media
                        .iter()
                        .filter(|item| item.id.starts_with(&prefix))
                        .map(|item| item.uri.clone())
                        .collect();
                    if !uris.is_empty() {
                        let videos = vec![true; uris.len()];
                        out.extend(crate::ui::images::session_lines_typed(
                            uris,
                            videos,
                            ctx.image_height,
                            3,
                            ctx.width.saturating_sub(5) as u16,
                            &[],
                            None,
                            None,
                        ));
                    }
                }
            }
            out
        }
        Content::Reasoning { text, time, .. } => {
            // thinking = "show": header + body with left bars.
            let content = reasoning_content(text);
            if content.is_empty() {
                return vec![];
            }
            let th = ctx.t();
            let done =
                time.as_ref().and_then(|t| t.completed).is_some() || m.time.completed.is_some();
            let bar_c = th.dec(th.background.base);
            let bar = vec![pad(3), s("┃", bar_c), pad(1)];
            let start = time.as_ref().map(|t| t.created).unwrap_or(m.time.created);
            let end = time.as_ref().and_then(|t| t.completed).or(m.time.completed);
            let header = if !done {
                vec![s(format!("{} Thinking", ctx.spinner()), warn60(ctx))]
            } else {
                let d = end
                    .map(|e| locale::duration((e - start).max(0)))
                    .unwrap_or_default();
                vec![s(
                    format!(
                        "Thought{}",
                        if d.is_empty() {
                            String::new()
                        } else {
                            format!(": {d}")
                        }
                    ),
                    warn60(ctx),
                )]
            };
            let mut out = vec![SLine::new(header).prefixed(&bar), SLine::blank()];
            for l in md_lines(ctx, &content, ctx.width.saturating_sub(5), true) {
                out.push(l.prefixed(&bar));
            }
            out
        }
        Content::Tool(t) => {
            let mut out = render_tool(ctx, m, t);
            if ctx.tool_images.get() {
                out.extend(tool_images(ctx, &[t]));
            }
            out
        }
    }
}

/// `inlineToolImages`: the image files of finished tool results, inline (an emptied `data:` URI is a payload the
/// store dropped) or stored as `media:` refs.
pub fn inline_tool_images(t: &ToolPart) -> Vec<String> {
    inline_tool_media(t)
        .into_iter()
        .filter_map(|(uri, video)| (!video).then_some(uri))
        .collect()
}

fn inline_tool_media(t: &ToolPart) -> Vec<(String, bool)> {
    if t.state.status == "streaming" || t.state.status == "running" {
        return vec![];
    }
    t.state
        .content
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|c| {
            c.kind == "file"
                && c.mime
                    .as_deref()
                    .is_some_and(|m| m.starts_with("image/") || m.starts_with("video/"))
        })
        .filter_map(|c| {
            Some((
                c.uri.clone()?,
                c.mime.as_deref().is_some_and(|m| m.starts_with("video/")),
            ))
        })
        .filter(|u| {
            (u.0.starts_with("data:") && !u.0.ends_with(','))
                || crate::app::media::media_hash(&u.0).is_some()
        })
        .collect()
}

/// `ToolImages` / `SessionImages` (`paddingLeft 3`, `paddingRight 2`).
pub(super) fn tool_images(ctx: &RCtx, tools: &[&ToolPart]) -> Vec<SLine> {
    if ctx.image_height == 0 {
        return vec![];
    }
    let files: Vec<(String, bool)> = tools.iter().flat_map(|t| inline_tool_media(t)).collect();
    let (uris, videos): (Vec<_>, Vec<_>) = files.into_iter().unzip();
    crate::ui::images::session_lines_typed(
        uris,
        videos,
        ctx.image_height,
        3,
        ctx.width.saturating_sub(5) as u16,
        &[],
        None,
        None,
    )
}

/// The images of a user message (`UserMessage`'s `images`): its image files, deduplicated like
/// `deduplicateVisibleImages`.
pub fn user_images(files: &[FileAttachment]) -> Vec<String> {
    user_media(files)
        .into_iter()
        .filter_map(|(uri, video)| (!video).then_some(uri))
        .collect()
}

pub fn user_media(files: &[FileAttachment]) -> Vec<(String, bool)> {
    let mut seen: HashMap<String, HashSet<String>> = HashMap::new();
    files
        .iter()
        .filter(|f| {
            let mime = f.mime.as_deref().unwrap_or("");
            let inline = f
                .source
                .as_ref()
                .and_then(|s| s.get("type"))
                .and_then(|t| t.as_str())
                == Some("inline");
            let Some(mention) = f
                .mention
                .as_ref()
                .map(|m| m.text.as_str())
                .filter(|t| mime.starts_with("image/") && inline && !t.is_empty())
            else {
                return true;
            };
            let meta = serde_json::to_string(&(mime, &f.name, &f.description, mention))
                .unwrap_or_default();
            let payload = f.uri.clone().or_else(|| f.data.clone()).unwrap_or_default();
            seen.entry(meta).or_default().insert(payload)
        })
        .filter(|f| {
            f.mime
                .as_deref()
                .is_some_and(|m| m.starts_with("image/") || m.starts_with("video/"))
        })
        .map(|f| {
            let video = f.mime.as_deref().is_some_and(|m| m.starts_with("video/"));
            (
                f.uri.clone().unwrap_or_else(|| {
                    format!(
                        "data:{};base64,{}",
                        f.mime.as_deref().unwrap_or(""),
                        f.data.as_deref().unwrap_or("")
                    )
                }),
                video,
            )
        })
        .collect()
}

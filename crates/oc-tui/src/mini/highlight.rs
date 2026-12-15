//! Highlight ranges to styled chunks (`lib/tree-sitter-styled-text.ts` `treeSitterToTextChunks`), an
//! emulation of the tree-sitter `markdown` + `markdown_inline` captures OpenTUI's markdown queries make
//! (including conceals), and code highlighting for the filetypes OpenTUI ships parsers for.

mod inline;

use super::cell::{Color, StyledChunk};
use super::theme::{MiniSyntax, StyleDef};
use inline::inline_highlights;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Meta {
    pub conceal: Option<String>,
    pub conceal_lines: bool,
    pub is_injection: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    pub start: usize,
    pub end: usize,
    pub group: String,
    pub meta: Meta,
}

fn hl(start: usize, end: usize, group: &str) -> Highlight {
    Highlight {
        start,
        end,
        group: group.into(),
        meta: Meta::default(),
    }
}

fn conceal(start: usize, end: usize, group: &str, with: &str, injection: bool) -> Highlight {
    Highlight {
        start,
        end,
        group: group.into(),
        meta: Meta {
            conceal: Some(with.into()),
            conceal_lines: false,
            is_injection: injection,
        },
    }
}

fn chunk_of(text: &str, style: Option<&StyleDef>, fallback_fg: Color) -> StyledChunk {
    StyledChunk {
        text: text.to_string(),
        fg: style.and_then(|s| s.fg).unwrap_or(fallback_fg),
        bg: style.and_then(|s| s.bg).unwrap_or(Color::TRANSPARENT),
        attrs: style.map(|s| s.attrs()).unwrap_or(0),
    }
}

fn specificity(group: &str) -> usize {
    group.split('.').count()
}

/// `treeSitterToTextChunks(content, highlights, syntaxStyle, {enabled, baseHighlight})`.
/// `fg` is the renderable's default foreground for chunks without a style color.
pub fn to_chunks(
    content: &str,
    highlights: &[Highlight],
    syntax: &MiniSyntax,
    conceal_enabled: bool,
    base_highlight: Option<&str>,
    fg: Color,
) -> Vec<StyledChunk> {
    to_chunks_ranged(
        content,
        highlights,
        syntax,
        conceal_enabled,
        base_highlight,
        fg,
    )
    .0
}

/// [`to_chunks`] plus each chunk's source byte range (`sourceRanges`; a conceal replacement covers the text it hides).
pub fn to_chunks_ranged(
    content: &str,
    highlights: &[Highlight],
    syntax: &MiniSyntax,
    conceal_enabled: bool,
    base_highlight: Option<&str>,
    fg: Color,
) -> (Vec<StyledChunk>, Vec<(usize, usize)>) {
    let mut chunks = Vec::new();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let default = syntax.default_style().copied();
    let base = base_highlight.and_then(|b| syntax.get(b)).copied();
    #[derive(Clone, Copy)]
    struct B {
        offset: usize,
        start: bool,
        idx: usize,
    }
    let mut bounds: Vec<B> = Vec::new();
    for (i, h) in highlights.iter().enumerate() {
        if h.start == h.end {
            continue;
        }
        bounds.push(B {
            offset: h.start,
            start: true,
            idx: i,
        });
        bounds.push(B {
            offset: h.end,
            start: false,
            idx: i,
        });
    }
    bounds.sort_by(|a, b| {
        a.offset
            .cmp(&b.offset)
            .then_with(|| match (a.start, b.start) {
                (false, true) => std::cmp::Ordering::Less,
                (true, false) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            })
    });
    let mut active: Vec<usize> = Vec::new();
    let mut current = 0usize;
    let slice = |a: usize, b: usize| content.get(a..b).unwrap_or("");
    let mut i = 0;
    while i < bounds.len() {
        let bd = bounds[i];
        if current < bd.offset && !active.is_empty() {
            let text = slice(current, bd.offset);
            let concealer = if conceal_enabled {
                active.iter().map(|i| &highlights[*i]).find(|h| {
                    h.meta.conceal.is_some()
                        || h.group == "conceal"
                        || h.group.starts_with("conceal.")
                })
            } else {
                None
            };
            if let Some(c) = concealer {
                let replacement = match &c.meta.conceal {
                    Some(r) => r.clone(),
                    None if c.group == "conceal.with.space" => " ".into(),
                    None => String::new(),
                };
                if !replacement.is_empty() {
                    chunks.push(chunk_of(&replacement, default.as_ref(), fg));
                    ranges.push((current, bd.offset));
                }
            } else {
                let mut groups: Vec<(usize, &Highlight)> =
                    active.iter().map(|i| (*i, &highlights[*i])).collect();
                groups.sort_by(|a, b| {
                    specificity(&a.1.group)
                        .cmp(&specificity(&b.1.group))
                        .then(a.0.cmp(&b.0))
                });
                let mut merged: StyleDef = base.unwrap_or_default();
                let mut any = base.is_some();
                for (_, g) in groups {
                    if let Some(s) = syntax.resolve(&g.group) {
                        any = true;
                        if s.fg.is_some() {
                            merged.fg = s.fg;
                        }
                        if s.bg.is_some() {
                            merged.bg = s.bg;
                        }
                        if s.bold.is_some() {
                            merged.bold = s.bold;
                        }
                        if s.italic.is_some() {
                            merged.italic = s.italic;
                        }
                        if s.underline.is_some() {
                            merged.underline = s.underline;
                        }
                        if s.dim.is_some() {
                            merged.dim = s.dim;
                        }
                    }
                }
                let style = if any { Some(merged) } else { default };
                chunks.push(chunk_of(text, style.as_ref(), fg));
                ranges.push((current, bd.offset));
            }
        } else if current < bd.offset {
            let style = base.or(default);
            chunks.push(chunk_of(slice(current, bd.offset), style.as_ref(), fg));
            ranges.push((current, bd.offset));
        }
        if bd.start {
            active.push(bd.idx);
        } else {
            active.retain(|x| *x != bd.idx);
            if conceal_enabled {
                let h = &highlights[bd.idx];
                let next = content.as_bytes().get(bd.offset).copied();
                if h.meta.conceal_lines && next == Some(b'\n') {
                    current = bd.offset + 1;
                    i += 1;
                    continue;
                }
                if let Some(c) = &h.meta.conceal {
                    if c == " " {
                        if next == Some(b' ') {
                            current = bd.offset + 1;
                            i += 1;
                            continue;
                        }
                    } else if c.is_empty()
                        && h.group == "conceal"
                        && !h.meta.is_injection
                        && next == Some(b' ')
                    {
                        current = bd.offset + 1;
                        i += 1;
                        continue;
                    }
                }
            }
        }
        current = bd.offset;
        i += 1;
    }
    if current < content.len() {
        let style = base.or(default);
        chunks.push(chunk_of(&content[current..], style.as_ref(), fg));
        ranges.push((current, content.len()));
    }
    (chunks, ranges)
}

/// Byte offset of every line start.
fn line_starts(s: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in s.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

/// Highlights for a markdown block rendered as `CodeRenderable(filetype: "markdown")`.
pub fn markdown_highlights(content: &str) -> Vec<Highlight> {
    let mut out: Vec<Highlight> = Vec::new();
    // Block level: ATX headings (whole heading + concealed marker) and the inline ranges.
    let mut inline_ranges: Vec<(usize, usize)> = Vec::new();
    let starts = line_starts(content);
    let mut in_fence: Option<(char, usize)> = None;
    for (li, &ls) in starts.iter().enumerate() {
        let le = starts.get(li + 1).map(|n| n - 1).unwrap_or(content.len());
        let line = &content[ls..le];
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if let Some((ch, n)) = in_fence {
            let run = trimmed.chars().take_while(|c| *c == ch).count();
            if indent <= 3 && run >= n && trimmed[run..].trim().is_empty() {
                in_fence = None;
            }
            continue;
        }
        if indent <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            let ch = trimmed
                .chars()
                .next()
                .expect("trimmed starts with a fence char");
            in_fence = Some((ch, trimmed.chars().take_while(|c| *c == ch).count()));
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if indent <= 3
            && (1..=6).contains(&hashes)
            && (trimmed.len() == hashes || trimmed[hashes..].starts_with([' ', '\t']))
        {
            let end = if li + 1 < starts.len() { le + 1 } else { le };
            out.push(Highlight {
                start: ls,
                end,
                group: format!("markup.heading.{hashes}"),
                meta: Meta::default(),
            });
            out.push(conceal(
                ls + indent,
                ls + indent + hashes,
                "conceal",
                "",
                false,
            ));
            let content_start = ls + indent + hashes + trimmed[hashes..].len()
                - trimmed[hashes..].trim_start().len();
            if content_start < le {
                inline_ranges.push((content_start, le));
            }
            continue;
        }
        if !trimmed.is_empty() {
            inline_ranges.push((ls + indent, le));
        }
    }
    // Merge consecutive paragraph lines into one inline range (one `inline` node per paragraph).
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in inline_ranges {
        match merged.last_mut() {
            Some(last)
                if content[last.1..s].bytes().all(|b| b == b'\n' || b == b' ')
                    && content[last.1..s].matches('\n').count() == 1
                    && !is_heading_line(content, s)
                    && !is_heading_line(content, last.0) =>
            {
                last.1 = e
            }
            _ => merged.push((s, e)),
        }
    }
    for (s, e) in merged {
        out.push(hl(s, e, "spell"));
        inline_highlights(content, s, e, &mut out);
    }
    out
}

fn is_heading_line(content: &str, at: usize) -> bool {
    let ls = content[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    content[ls..].trim_start_matches(' ').starts_with('#')
}

pub fn has_parser(filetype: &str) -> bool {
    matches!(
        filetype,
        "javascript"
            | "javascriptreact"
            | "typescript"
            | "typescriptreact"
            | "markdown"
            | "markdown_inline"
            | "zig"
    )
}

/// Code highlighting for `filetype` (approximated with syntect scopes mapped to tree-sitter groups).
pub fn code_highlights(content: &str, filetype: &str) -> Vec<Highlight> {
    if filetype == "markdown" {
        return markdown_highlights(content);
    }
    if !has_parser(filetype) {
        return vec![];
    }
    let lang = match filetype {
        "typescriptreact" | "javascriptreact" | "typescript" | "javascript" => "typescript",
        other => other,
    };
    let Some(lines) = crate::ui::highlight::scopes(content, lang) else {
        return vec![];
    };
    let starts = line_starts(content);
    let mut out = Vec::new();
    for (li, toks) in lines.into_iter().enumerate() {
        let base = starts.get(li).copied().unwrap_or(0);
        for (a, b, scope) in toks {
            if let Some(scope) = scope {
                out.push(hl(base + a as usize, base + b as usize, scope));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;

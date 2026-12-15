//! Inline markdown highlighting (split from `highlight` for size):
//! `markdown_inline` captures — emphasis, code spans, links, images.

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};

use super::{Highlight, Meta, conceal, hl};

/// `markdown_inline` captures for `content[s..e]` (all marked as injections).
pub(super) fn inline_highlights(content: &str, s: usize, e: usize, out: &mut Vec<Highlight>) {
    let text = &content[s..e];
    let inj = |h: Highlight| Highlight {
        meta: Meta {
            is_injection: true,
            ..h.meta
        },
        ..h
    };
    let mut push = |h: Highlight| out.push(inj(h));
    // Code spans follow tree-sitter-markdown-inline's scanner; the rest of the inline syntax is parsed
    // on a copy with the spans masked out.
    let spans = code_spans(text);
    let mut masked = text.as_bytes().to_vec();
    for (i, b) in masked.iter_mut().enumerate() {
        if spans.iter().any(|(x, y, _)| i >= *x && i < *y) {
            *b = b'x';
        } else if *b == b'`' {
            *b = b'\'';
        }
    }
    let masked = String::from_utf8(masked).unwrap_or_else(|_| text.to_string());
    let mut covered: Vec<(usize, usize)> = Vec::new();
    for (x, y, n) in &spans {
        let (a, b) = (s + x, s + y);
        push(hl(a, b, "markup.raw"));
        push(hl(a, b, "nospell"));
        push(conceal(a, a + n, "conceal", "", true));
        push(conceal(b - n, b, "conceal", "", true));
        covered.push((a, b));
    }
    // Reference links need no definition in tree-sitter's grammar.
    let mut unknown = |_: pulldown_cmark::BrokenLink<'_>| {
        Some((
            pulldown_cmark::CowStr::from(""),
            pulldown_cmark::CowStr::from(""),
        ))
    };
    let parser = Parser::new_with_broken_link_callback(
        &masked,
        Options::ENABLE_STRIKETHROUGH,
        Some(&mut unknown),
    )
    .into_offset_iter();
    let events: Vec<(Event, std::ops::Range<usize>)> = parser.collect();
    let mut idx = 0;
    while idx < events.len() {
        let (ev, r) = &events[idx];
        let (a, b) = (s + r.start, s + r.end);
        match ev {
            Event::Start(Tag::Emphasis)
            | Event::Start(Tag::Strong)
            | Event::Start(Tag::Strikethrough) => {
                let (group, n) = match ev {
                    Event::Start(Tag::Emphasis) => ("markup.italic", 1),
                    Event::Start(Tag::Strong) => ("markup.strong", 2),
                    _ => (
                        "markup.strikethrough",
                        content[a..b].chars().take_while(|c| *c == '~').count(),
                    ),
                };
                push(hl(a, b, group));
                push(conceal(a, a + n, "conceal", "", true));
                push(conceal(b - n, b, "conceal", "", true));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            })
            | Event::Start(Tag::Image {
                link_type,
                dest_url,
                ..
            }) => {
                let image = matches!(ev, Event::Start(Tag::Image { .. }));
                let raw = &content[a..b];
                // Find the end of the link text: the matching `]`.
                let open = if image { a + 1 } else { a };
                let close = find_close_bracket(content, open, b);
                match link_type {
                    LinkType::Autolink | LinkType::Email => {
                        push(hl(a, b, "markup.link.url"));
                        push(hl(a, b, "nospell"));
                    }
                    LinkType::Inline if !image => {
                        if let Some(close) = close {
                            push(conceal(open, open + 1, "conceal", "", true));
                            push(hl(open + 1, close, "markup.link.label"));
                            push(hl(close, close + 1, "markup.link.bracket.close"));
                            push(conceal(close, close + 1, "conceal", " ", true));
                            let paren = close + 1;
                            push(hl(paren, paren + 1, "markup.link"));
                            push(hl(b - 1, b, "markup.link"));
                            let inner = &content[paren + 1..b - 1];
                            let lead = inner.len() - inner.trim_start().len();
                            let dest_start = paren + 1 + lead;
                            let dest_len = raw_dest_len(&content[dest_start..b - 1], dest_url);
                            push(hl(dest_start, dest_start + dest_len, "markup.link.url"));
                            push(hl(dest_start, dest_start + dest_len, "nospell"));
                            let rest = &content[dest_start + dest_len..b - 1];
                            let tlead = rest.len() - rest.trim_start().len();
                            let title = rest.trim();
                            if !title.is_empty() {
                                let ts = dest_start + dest_len + tlead;
                                push(hl(ts, ts + title.len(), "markup.link.label"));
                            }
                        }
                    }
                    _ if image => {
                        if let Some(close) = close {
                            push(hl(open + 1, close, "markup.link.label"));
                            push(conceal(a, open + 1, "markup.link", "", true));
                            push(conceal(close, b, "markup.link", "", true));
                        }
                    }
                    LinkType::Reference | LinkType::ReferenceUnknown => {
                        if let Some(close) = close {
                            push(hl(open + 1, close, "markup.link.label"));
                            push(conceal(open, open + 1, "markup.link", "", true));
                            push(conceal(close, b, "markup.link", "", true));
                        }
                    }
                    LinkType::Collapsed
                    | LinkType::CollapsedUnknown
                    | LinkType::Shortcut
                    | LinkType::ShortcutUnknown => {
                        if let Some(close) = close {
                            push(hl(open + 1, close, "markup.link.label"));
                            push(hl(open + 1, close, "nospell"));
                            push(conceal(open, open + 1, "markup.link", "", true));
                            push(conceal(close, b, "markup.link", "", true));
                        }
                    }
                    _ => {}
                }
                let _ = raw;
            }
            Event::HardBreak => {
                let raw = &content[a..b];
                let end = if raw.ends_with('\n') { b - 1 } else { b };
                push(hl(a, end, "string.escape"));
            }
            _ => {}
        }
        idx += 1;
    }
    // Backslash escapes and entity references (outside code spans).
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let abs = s + i;
        if covered.iter().any(|(x, y)| abs >= *x && abs < *y) {
            i += 1;
            continue;
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            push(hl(abs, abs + 2, "string.escape"));
            i += 2;
            continue;
        }
        if bytes[i] == b'&'
            && let Some(semi) = text[i..].find(';')
        {
            let ent = &text[i..i + semi + 1];
            let replacement = match ent {
                "&nbsp;" => Some(""),
                "&lt;" => Some("<"),
                "&gt;" => Some(">"),
                "&amp;" => Some("&"),
                "&quot;" => Some("\""),
                "&ensp;" | "&emsp;" => Some(" "),
                _ => None,
            };
            if ent.len() > 2
                && ent[1..ent.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '#')
            {
                push(hl(abs, abs + ent.len(), "character.special"));
                if let Some(r) = replacement {
                    push(conceal(abs, abs + ent.len(), "character.special", r, true));
                }
                i += ent.len();
                continue;
            }
        }
        i += 1;
    }
    // Autolink `<...>` brackets are concealed by `addMarkdownLinkHighlights`.
    let urls: Vec<(usize, usize)> = out
        .iter()
        .filter(|h| h.group == "markup.link.url")
        .map(|h| (h.start, h.end))
        .collect();
    for (a, b) in urls {
        if content.as_bytes().get(a) == Some(&b'<') && content.as_bytes().get(b - 1) == Some(&b'>')
        {
            for h in out
                .iter_mut()
                .filter(|h| h.group == "markup.link.url" && h.start == a && h.end == b)
            {
                h.start = a + 1;
                h.end = b - 1;
            }
            out.push(conceal(a, a + 1, "conceal", "", true));
            out.push(conceal(b - 1, b, "conceal", "", true));
        }
    }
}

/// Code spans as tree-sitter-markdown-inline's external scanner finds them: an opening run of `n`
/// backticks needs a later run of exactly `n`; inside the span, any run of at least `n` closes it with
/// its last `n` backticks. Returns `(start, end, n)` byte ranges.
fn code_spans(text: &str) -> Vec<(usize, usize, usize)> {
    let b = text.as_bytes();
    let run = |i: usize| b[i..].iter().take_while(|c| **c == b'`').count();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }
        if b[i] != b'`' {
            i += 1;
            continue;
        }
        let level = run(i);
        let mut j = i + level;
        let mut close = 0;
        while j < b.len() {
            if b[j] == b'`' {
                close += 1;
            } else {
                if close == level {
                    break;
                }
                close = 0;
            }
            j += 1;
        }
        if close != level {
            i += 1;
            continue;
        }
        let mut k = i + level;
        let mut end = None;
        while k < b.len() {
            if b[k] == b'`' {
                let r = run(k);
                if r >= level {
                    end = Some(k + r);
                    break;
                }
                k += r;
            } else {
                k += 1;
            }
        }
        match end {
            Some(e) => {
                out.push((i, e, level));
                i = e;
            }
            None => i += 1,
        }
    }
    out
}

fn find_close_bracket(content: &str, open: usize, end: usize) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < end {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn raw_dest_len(after: &str, dest: &str) -> usize {
    if after.starts_with('<') {
        return after.find('>').map(|i| i + 1).unwrap_or(after.len());
    }
    if after.starts_with(dest) {
        return dest.len();
    }
    after.find(char::is_whitespace).unwrap_or(after.len())
}

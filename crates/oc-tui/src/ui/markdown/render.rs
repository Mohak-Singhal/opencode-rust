//! The pulldown-cmark event walk: block and inline state (`Ctx`) and the [`render`] entry point.

use super::MdOpts;
use super::diagram::{latex_diagram_lines, mermaid_diagram_lines};
use super::inline::{bare_urls, split_math_segments};
use super::table::{Table, render_table};
use crate::ui::highlight::{highlight, token_style};
use crate::ui::text::{Click, SLine, Seg, Wrap, wrap};
use crate::util::session_mention::{parse_session_mention, session_mentions};
use pulldown_cmark::{
    CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeStream,
};
use ratatui::style::{Modifier, Style};

struct Ctx<'a> {
    o: &'a MdOpts<'a>,
    out: Vec<SLine>,
    inline: Vec<Seg>,
    styles: Vec<Style>,
    prefix: Vec<Seg>,
    lists: Vec<Option<u64>>,
    width: usize,
    code: Option<(String, String)>,
    table: Option<Table>,
    link: Option<String>,
    pending_item: Option<Vec<Seg>>,
    /// FNV-1a hash of the source text consumed so far (outside code blocks): the streaming
    /// last-good key's document half (`merman::render_mermaid_styled_cached`).
    hash: u64,
    /// Code blocks seen so far in this render.
    ordinal: usize,
    /// `(hash, ordinal)` captured when the current code block opened.
    fence: (u64, usize),
}

impl<'a> Ctx<'a> {
    fn style(&self) -> Style {
        *self.styles.last().unwrap()
    }
    fn st(&self, c: crate::theme::Rgba) -> Style {
        if self.o.mono {
            Style::default().fg(self.o.fg.tui())
        } else {
            Style::default().fg(c.tui())
        }
    }
    fn push_text(&mut self, text: &str, style: Style) {
        if let Some(t) = self.table.as_mut() {
            t.cell.push(Seg::new(text.to_string(), style));
            return;
        }
        self.inline.push(Seg::new(text.to_string(), style));
    }
    /// Prose text: session IDs become links (`linkChunks`). Tables are not prose blocks.
    fn push_prose(&mut self, text: &str, style: Style) {
        let Some(links) = self.o.links.filter(|_| self.table.is_none()) else {
            return self.push_text(text, style);
        };
        let mut at = 0;
        for m in session_mentions(text) {
            if m.start > at {
                self.push_text(&text[at..m.start], style);
            }
            let raw = &text[m.start..m.end];
            match links.label(&m.id) {
                Some(label) => {
                    let shown = if self.o.conceal {
                        format!("@{label}")
                    } else {
                        raw.to_string()
                    };
                    let link = self.link_style(style);
                    self.inline
                        .push(Seg::new(shown, link).on_click(Click::SessionLink(m.id)));
                }
                None => self.push_text(raw, style),
            }
            at = m.end;
        }
        if at < text.len() {
            self.push_text(&text[at..], style);
        }
    }
    /// The chunk restyled as `markup.link.url`: its foreground and attributes, underlined.
    fn link_style(&self, style: Style) -> Style {
        let url = token_style(self.o.syntax.get("markup.link.url"));
        let mut s = style;
        s.fg = url.fg.or(style.fg);
        s.add_modifier = url.add_modifier | Modifier::UNDERLINED;
        s.sub_modifier = Modifier::empty();
        s
    }
    fn flush(&mut self) {
        if self.inline.is_empty() && self.pending_item.is_none() {
            return;
        }
        let mut first_prefix = self.prefix.clone();
        let mut rest_prefix = self.prefix.clone();
        if let Some(marker) = self.pending_item.take() {
            let mw: usize = marker.iter().map(|s| s.width()).sum();
            first_prefix.extend(marker);
            rest_prefix.push(Seg::new(" ".repeat(mw), Style::default()));
        }
        let pw: usize = first_prefix.iter().map(|s| s.width()).sum();
        let segs = std::mem::take(&mut self.inline);
        let lines = wrap(&segs, self.width.saturating_sub(pw).max(1), Wrap::Word);
        for (i, l) in lines.into_iter().enumerate() {
            let p = if i == 0 { &first_prefix } else { &rest_prefix };
            self.out.push(SLine::new(l).prefixed(p));
        }
    }
    fn blank(&mut self) {
        if !self.out.is_empty()
            && self
                .out
                .last()
                .is_some_and(|l| !l.segs.is_empty() || l.bg.is_some())
        {
            if self.prefix.is_empty() {
                self.out.push(SLine::blank());
            } else {
                self.out.push(SLine::new(self.prefix.clone()));
            }
        }
    }
}

/// Render markdown text to lines of at most `width` cells.
pub fn render(text: &str, width: usize, o: &MdOpts) -> Vec<SLine> {
    let width = width.max(4);
    let base = Style::default().fg(o.fg.tui());
    let mut c = Ctx {
        o,
        out: Vec::new(),
        inline: Vec::new(),
        styles: vec![base],
        prefix: Vec::new(),
        lists: Vec::new(),
        width,
        code: None,
        table: None,
        link: None,
        pending_item: None,
        hash: 0xcbf2_9ce4_8422_2325,
        ordinal: 0,
        fence: (0, 0),
    };
    let md = &o.theme.markdown;
    // Adjacent text events are one run, as OpenTUI's chunks are: a session ID or URL is not split at `_`.
    let parser = TextMergeStream::new(Parser::new_ext(
        text,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    ));
    for ev in parser {
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    c.blank_if_needed();
                    let mut s = c.st(md.heading).add_modifier(Modifier::BOLD);
                    if level == HeadingLevel::H1 {
                        s = s.add_modifier(Modifier::UNDERLINED);
                    }
                    c.styles.push(s);
                    if !o.conceal {
                        let n = match level {
                            HeadingLevel::H1 => 1,
                            HeadingLevel::H2 => 2,
                            HeadingLevel::H3 => 3,
                            HeadingLevel::H4 => 4,
                            HeadingLevel::H5 => 5,
                            HeadingLevel::H6 => 6,
                        };
                        c.push_text(&format!("{} ", "#".repeat(n)), s);
                    }
                }
                Tag::BlockQuote(_) => {
                    c.flush();
                    let s = c.st(md.block_quote);
                    c.prefix.push(Seg::new("│ ", s));
                    c.styles
                        .push(c.st(md.block_quote).add_modifier(Modifier::ITALIC));
                }
                Tag::CodeBlock(kind) => {
                    c.fence = (c.hash, c.ordinal);
                    c.ordinal += 1;
                    c.flush();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => {
                            l.split_whitespace().next().unwrap_or("").to_string()
                        }
                        CodeBlockKind::Indented => String::new(),
                    };
                    // Mermaid fences render as diagrams when they parse as
                    // flowcharts (CodeBlock end); defer the opening fence
                    // so a fallback can restore the raw fence rendering.
                    if !o.conceal
                        && !lang.eq_ignore_ascii_case("mermaid")
                        && !lang.eq_ignore_ascii_case("latex")
                        && !lang.eq_ignore_ascii_case("math")
                    {
                        let p = c.prefix.clone();
                        c.out.push(
                            SLine::new(vec![Seg::new(format!("```{lang}"), c.st(md.code))])
                                .prefixed(&p),
                        );
                    }
                    c.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    c.flush();
                    c.lists.push(start);
                }
                Tag::Item => {
                    c.flush();
                    let depth = c.lists.len().saturating_sub(1);
                    let indent = "  ".repeat(depth);
                    let marker = match c.lists.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{indent}{n}. ");
                            *n += 1;
                            vec![Seg::new(m, c.st(md.list_enumeration))]
                        }
                        _ => vec![Seg::new(format!("{indent}- "), c.st(md.list_item))],
                    };
                    c.pending_item = Some(marker);
                }
                Tag::Emphasis => {
                    let s = c.style().add_modifier(Modifier::ITALIC);
                    let s = if o.mono { s } else { s.fg(md.emphasis.tui()) };
                    if !o.conceal {
                        c.push_text("*", s);
                    }
                    c.styles.push(s);
                }
                Tag::Strong => {
                    let s = c.style().add_modifier(Modifier::BOLD);
                    let s = if o.mono { s } else { s.fg(md.strong.tui()) };
                    if !o.conceal {
                        c.push_text("**", s);
                    }
                    c.styles.push(s);
                }
                Tag::Strikethrough => {
                    let s = c.style().add_modifier(Modifier::CROSSED_OUT);
                    c.styles.push(s);
                }
                Tag::Link { dest_url, .. } => {
                    let s = c.st(md.link_text).add_modifier(Modifier::UNDERLINED);
                    if !o.conceal {
                        c.push_text("[", c.style());
                    }
                    c.styles.push(s);
                    c.link = Some(dest_url.to_string());
                }
                Tag::Image { dest_url, .. } => {
                    let s = c.st(md.image_text);
                    c.styles.push(s);
                    c.link = Some(dest_url.to_string());
                }
                Tag::Table(_) => {
                    c.flush();
                    c.table = Some(Table::default());
                }
                Tag::TableHead => {
                    if let Some(t) = c.table.as_mut() {
                        t.in_head = true;
                    }
                    c.styles.push(c.style().add_modifier(Modifier::BOLD));
                }
                Tag::TableRow => {}
                Tag::TableCell => {}
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    c.flush();
                    c.blank();
                }
                TagEnd::Heading(_) => {
                    c.styles.pop();
                    c.flush();
                    c.blank();
                }
                TagEnd::BlockQuote(_) => {
                    c.flush();
                    c.prefix.pop();
                    c.styles.pop();
                    c.blank();
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, code)) = c.code.take() {
                        let code = code.strip_suffix('\n').unwrap_or(&code).to_string();
                        let p = c.prefix.clone();
                        let pw: usize = p.iter().map(|s| s.width()).sum();
                        let available = width.saturating_sub(pw).max(1);
                        // Merman: mermaid fences render as diagrams; latex/math fences as math.
                        let diagram_lines = if lang.eq_ignore_ascii_case("mermaid") {
                            mermaid_diagram_lines(&code, available, o, base, c.fence)
                        } else if lang.eq_ignore_ascii_case("latex")
                            || lang.eq_ignore_ascii_case("math")
                        {
                            latex_diagram_lines(&code, o, base)
                        } else {
                            None
                        };
                        if let Some(diagram_lines) = diagram_lines {
                            for segs in diagram_lines {
                                c.out.push(SLine::new(segs).prefixed(&p));
                            }
                        } else {
                            if !o.conceal
                                && (lang.eq_ignore_ascii_case("mermaid")
                                    || lang.eq_ignore_ascii_case("latex")
                                    || lang.eq_ignore_ascii_case("math"))
                            {
                                c.out.push(
                                    SLine::new(vec![Seg::new(format!("```{lang}"), c.st(md.code))])
                                        .prefixed(&p),
                                );
                            }
                            let lines = if o.mono {
                                code.split('\n')
                                    .map(|l| vec![Seg::new(l.to_string(), base)])
                                    .collect()
                            } else {
                                highlight(&code, &lang, o.syntax)
                            };
                            for l in lines {
                                for wl in wrap(&l, available, Wrap::Char) {
                                    c.out.push(SLine::new(wl).prefixed(&p));
                                }
                            }
                            if !o.conceal {
                                c.out.push(
                                    SLine::new(vec![Seg::new("```", c.st(md.code))]).prefixed(&p),
                                );
                            }
                        }
                    }
                    c.blank();
                }
                TagEnd::List(_) => {
                    c.flush();
                    c.lists.pop();
                    if c.lists.is_empty() {
                        c.blank();
                    }
                }
                TagEnd::Item => c.flush(),
                TagEnd::Emphasis => {
                    let s = c.styles.pop().unwrap_or(base);
                    if !o.conceal {
                        c.push_text("*", s);
                    }
                }
                TagEnd::Strong => {
                    let s = c.styles.pop().unwrap_or(base);
                    if !o.conceal {
                        c.push_text("**", s);
                    }
                }
                TagEnd::Strikethrough => {
                    c.styles.pop();
                }
                TagEnd::Link => {
                    c.styles.pop();
                    if let Some(url) = c.link.take() {
                        let ls = c.st(md.link).add_modifier(Modifier::UNDERLINED);
                        if o.conceal {
                            c.push_text(&format!(" ({url})"), ls);
                        } else {
                            c.push_text("](", c.style());
                            c.push_text(&url, ls);
                            c.push_text(")", c.style());
                        }
                    }
                }
                TagEnd::Image => {
                    c.styles.pop();
                    if let Some(url) = c.link.take() {
                        c.push_text(&format!(" ({url})"), c.st(md.image));
                    }
                }
                TagEnd::TableCell => {
                    if let Some(t) = c.table.as_mut() {
                        let cell = std::mem::take(&mut t.cell);
                        t.row.push(cell);
                    }
                }
                TagEnd::TableHead => {
                    c.styles.pop();
                    if let Some(t) = c.table.as_mut() {
                        let row = std::mem::take(&mut t.row);
                        t.rows.push(row);
                        t.head_rows = t.rows.len();
                        t.in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(t) = c.table.as_mut() {
                        let row = std::mem::take(&mut t.row);
                        t.rows.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some(t) = c.table.take() {
                        let border = c.st(o.theme.border);
                        let p = c.prefix.clone();
                        for l in render_table(
                            &t,
                            width.saturating_sub(p.iter().map(|s| s.width()).sum()),
                            border,
                        ) {
                            c.out.push(l.prefixed(&p));
                        }
                    }
                    c.blank();
                }
                _ => {}
            },
            Event::Text(t) => {
                if c.code.is_none() {
                    // Source text before any later fence identifies this document's blocks
                    // across streaming updates; fence content itself is excluded.
                    c.hash = fnv1a(&t, c.hash);
                }
                if let Some((_, code)) = c.code.as_mut() {
                    code.push_str(&t);
                } else if o.conceal && !o.mono && c.link.is_none() && t.contains('$') {
                    // Inline math (`$…$`): upstream `useInlineMath` replaces the span with the
                    // latex plugin's one-row rendering when concealing; unparseable math stays as typed.
                    let s = c.style();
                    for (seg, tex) in split_math_segments(&t) {
                        match tex.and_then(|tex| crate::merman::math::inline_latex_text(&tex)) {
                            Some(rendered) => c.push_text(&rendered, s),
                            None => {
                                if seg.contains('$') {
                                    for (a, b) in bare_urls(&seg) {
                                        let _ = (a, b);
                                    }
                                    c.push_text(&seg, s);
                                } else {
                                    c.push_text(&seg, s);
                                }
                            }
                        }
                    }
                } else {
                    let s = c.style();
                    if c.link.is_some() {
                        c.push_text(&t, s);
                    } else {
                        // OpenTUI 0.7's `detectLinks` gives bare URLs the link label's look.
                        let label = c.st(md.link_text);
                        let bare = s
                            .patch(Style {
                                fg: label.fg,
                                ..Style::default()
                            })
                            .add_modifier(Modifier::UNDERLINED);
                        let mut at = 0;
                        for (a, b) in bare_urls(&t) {
                            if a > at {
                                c.push_prose(&t[at..a], s);
                            }
                            c.push_text(&t[a..b], bare);
                            at = b;
                        }
                        if at < t.len() {
                            c.push_prose(&t[at..], s);
                        }
                    }
                }
            }
            Event::Code(t) => {
                c.hash = fnv1a(&t, c.hash);
                let style = if o.mono {
                    base
                } else {
                    token_style(o.syntax.get("markup.raw.inline"))
                };
                if !o.conceal {
                    c.push_text("`", style);
                }
                // A code span links only when it is exactly a session ID, so a command such as
                // `opencode --session ses_…` stays copyable.
                if c.link.is_none() && parse_session_mention(&t).is_some() {
                    c.push_prose(&t, style);
                } else {
                    c.push_text(&t, style);
                }
                if !o.conceal {
                    c.push_text("`", style);
                }
            }
            Event::SoftBreak => c.push_text(" ", base),
            Event::HardBreak => c.push_text("\n", base),
            Event::Rule => {
                c.flush();
                let s = c.st(md.horizontal_rule);
                c.out.push(SLine::new(vec![Seg::new("─".repeat(width), s)]));
                c.blank();
            }
            Event::TaskListMarker(done) => {
                let marker = if done { "[x] " } else { "[ ] " };
                c.push_text(marker, c.st(md.list_item));
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                let s = c.style();
                c.push_text(h.trim_end_matches('\n'), s);
            }
            _ => {}
        }
    }
    c.flush();
    while c.out.last().is_some_and(|l| {
        l.segs
            .iter()
            .all(|s| s.text.trim().is_empty() || s.text == "│ ")
    }) {
        c.out.pop();
    }
    c.out
}

impl Ctx<'_> {
    fn blank_if_needed(&mut self) {
        self.flush();
    }
}

/// FNV-1a fold for the streaming last-good block key.
fn fnv1a(text: &str, mut hash: u64) -> u64 {
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

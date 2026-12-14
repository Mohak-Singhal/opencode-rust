//! OpenTUI `MarkdownRenderable` in `internalBlockMode: "top-level"` (`renderables/Markdown.ts`): top-level
//! marked tokens become render blocks (paragraph-like blocks are highlighted markdown code, lists are
//! marker + content rows, code blocks, block quotes, rules and borderless column tables), stacked with
//! one-row top margins between separated blocks. Streaming keeps the trailing tokens unstable.

mod blocks;
mod code;
mod inline;
mod table;

use super::cell::{Buffer, Color, Glyph, StyledChunk, attr};
use super::highlight::markdown_highlights;
use super::marked::{Kind, ParseState, Token, parse_incremental};
use super::text::{WrapMode, layout};
use super::theme::MiniSyntax;

use blocks::{blockquote, hr, list};
pub use code::{code_block, info_string_filetype};
use code::{fnv1a, render_code};
use inline::style_bare_urls;
use table::table;

pub struct MdStyle<'a> {
    pub syntax: &'a MiniSyntax,
    /// Renderable foreground (`entryColor`).
    pub fg: Color,
    pub mono: bool,
}

/// A rendered top-level block: its top margin and its rows.
pub struct Block {
    pub margin_top: usize,
    pub buf: Buffer,
}

pub struct Rendered {
    pub blocks: Vec<Block>,
    /// `_stableBlockCount`.
    pub stable: usize,
}

impl Rendered {
    /// `renderable.y` of each block within the markdown root.
    pub fn ys(&self) -> Vec<usize> {
        let mut y = 0;
        let mut out = Vec::new();
        for b in &self.blocks {
            y += b.margin_top;
            out.push(y);
            y += b.buf.height as usize;
        }
        out
    }
    pub fn height(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| b.margin_top + b.buf.height as usize)
            .sum::<usize>()
            .max(1)
    }
    /// The whole surface as one buffer.
    pub fn compose(&self, width: u16) -> Buffer {
        let mut out = Buffer::new(width, self.height() as u16);
        let ys = self.ys();
        for (b, y) in self.blocks.iter().zip(ys) {
            blit(&mut out, &b.buf, 0, y as i32);
        }
        out
    }
}

/// Copy `src` into `dst` at (x, y), skipping never-written cells.
pub fn blit(dst: &mut Buffer, src: &Buffer, x: i32, y: i32) {
    for sy in 0..src.height {
        for sx in 0..src.width {
            let c = src.get(sx, sy);
            if matches!(c.glyph, Glyph::Empty) {
                continue;
            }
            let (dx, dy) = (x + sx as i32, y + sy as i32);
            if dx < 0 || dy < 0 || dx >= dst.width as i32 || dy >= dst.height as i32 {
                continue;
            }
            let i = dy as usize * dst.width as usize + dx as usize;
            dst.cells[i] = c.clone();
        }
    }
}

fn is_separated(t: &Token) -> bool {
    matches!(
        t.kind,
        Kind::Code { .. } | Kind::Table { .. } | Kind::Blockquote { .. } | Kind::Hr
    )
}

fn is_separated_top_level(t: &Token) -> bool {
    matches!(t.kind, Kind::Heading { .. } | Kind::List { .. }) || is_separated(t)
}

fn trailing_breaks(s: &str) -> bool {
    let t = s.trim_end_matches('\n');
    s.len() - t.len() >= 2 || s.ends_with("\r\n\r\n") || s.ends_with("\n\r\n")
}

/// `normalizeScrollbackMarkdownBlockRaw`: drop trailing newlines.
fn strip_trailing_newlines(raw: &str) -> &str {
    raw.trim_end_matches(['\n', '\r'])
}

/// Render text chunks word-wrapped into a buffer of `width` columns.
fn text_buffer(chunks: &[StyledChunk], width: usize, mode: WrapMode) -> Buffer {
    let lines = layout(chunks, width, mode, false);
    let mut buf = Buffer::new(width as u16, lines.len().max(1) as u16);
    for (i, l) in lines.iter().enumerate() {
        buf.draw_chunks(0, i as i32, &l.chunks, width);
    }
    buf
}

/// A `CodeRenderable` with `filetype: "markdown"` and conceal, its chunks passed through `detectLinks`.
fn markdown_code(content: &str, width: usize, st: &MdStyle, base: Option<&str>) -> Buffer {
    let highlights = markdown_highlights(content);
    let (chunks, ranges) =
        super::highlight::to_chunks_ranged(content, &highlights, st.syntax, true, base, st.fg);
    let chunks = style_bare_urls(content, &highlights, chunks, &ranges, st);
    text_buffer(&chunks, width, WrapMode::Word)
}

fn render_block(token: &Token, width: usize, st: &MdStyle, key: (u64, usize)) -> Option<Buffer> {
    Some(match &token.kind {
        Kind::Code { lang, text } => {
            render_code(text, lang.as_deref(), width, st, false, Some(key))
        }
        Kind::Table { header, rows, .. } => {
            if header.is_empty() || rows.is_empty() {
                markdown_code(&token.raw, width, st, None)
            } else {
                table(header, rows, width, st)
            }
        }
        Kind::Blockquote { .. } => blockquote(token, width, st),
        Kind::List { .. } => list(token, width, st),
        Kind::Hr => hr(width, st),
        _ => {
            let raw = strip_trailing_newlines(&token.raw);
            if raw.is_empty() {
                return None;
            }
            markdown_code(raw, width, st, None)
        }
    })
}

/// Parse `content` incrementally (keeping the previous state) and render its top-level blocks.
pub fn render(
    content: &str,
    prev: Option<&ParseState>,
    streaming: bool,
    width: usize,
    st: &MdStyle,
) -> (ParseState, Rendered) {
    let state = parse_incremental(content, prev, if streaming { 2 } else { 0 });
    let rendered = render_state(&state, width, st);
    (state, rendered)
}

/// Render already parsed tokens.
pub fn render_state(state: &ParseState, width: usize, st: &MdStyle) -> Rendered {
    let mut blocks: Vec<Block> = Vec::new();
    let mut tokens_of: Vec<(&Token, usize)> = Vec::new();
    let mut gap = String::new();
    // Streaming last-good keys: hash of preceding source + code-block ordinal, stable across
    // append-only updates of this document (nested fences render without retention).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut ordinal: usize = 0;
    for (i, t) in state.tokens.iter().enumerate() {
        let key = (hash, ordinal);
        if matches!(t.kind, Kind::Code { .. }) {
            ordinal += 1;
        }
        hash = fnv1a(&t.raw, hash);
        if t.kind == Kind::Space {
            gap.push_str(&t.raw);
            continue;
        }
        let margin = match tokens_of.last() {
            Some((prev, _)) => {
                let paragraphs = matches!(prev.kind, Kind::Paragraph { .. })
                    && matches!(t.kind, Kind::Paragraph { .. })
                    && trailing_breaks(&format!("{}{}", prev.raw, gap));
                usize::from(is_separated_top_level(prev) || is_separated_top_level(t) || paragraphs)
            }
            None => 0,
        };
        tokens_of.push((t, i + 1));
        gap.clear();
        if let Some(buf) = render_block(t, width, st, key) {
            blocks.push(Block {
                margin_top: margin,
                buf,
            });
        }
    }
    let stable = tokens_of
        .iter()
        .take_while(|(_, end)| *end <= state.stable)
        .count();
    let _ = attr::BOLD;
    Rendered { blocks, stable }
}

#[cfg(test)]
mod tests;

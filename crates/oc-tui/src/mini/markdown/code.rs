//! Fenced code blocks: filetype resolution, mermaid and LaTeX diagram rendering, and highlighted code buffers.

use super::blocks::border_color;
use super::{MdStyle, text_buffer};
use crate::mini::cell::{Buffer, Color, StyledChunk, attr};
use crate::mini::highlight::{code_highlights, to_chunks};
use crate::mini::text::WrapMode;

pub(super) static BLANK_END: once_cell::sync::Lazy<regex::Regex> =
    once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"\n[ \t]*\n$").expect("constant regex pattern is valid")
    });

/// `infoStringToFiletype(lang)`.
pub fn info_string_filetype(lang: &str) -> Option<String> {
    let first = lang.split_whitespace().next().unwrap_or("").to_lowercase();
    let ft = match first.as_str() {
        "" => return None,
        "js" | "javascript" | "mjs" | "cjs" => "javascript",
        "jsx" | "javascriptreact" => "javascriptreact",
        "ts" | "typescript" | "mts" | "cts" => "typescript",
        "tsx" | "typescriptreact" => "typescriptreact",
        "md" | "markdown" => "markdown",
        "zig" => "zig",
        other => return Some(other.to_string()),
    };
    Some(ft.into())
}

/// FNV-1a fold for the streaming last-good block key (mirrors `ui::markdown`).
pub(super) fn fnv1a(text: &str, mut hash: u64) -> u64 {
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Mermaid fence → terminal-grid buffer, `None` if unsupported. With a `key` (top-level fences
/// of a streaming document), a broken replacement keeps the block's last good diagram.
fn mermaid_buffer(
    text: &str,
    width: usize,
    st: &MdStyle,
    key: Option<(u64, usize)>,
) -> Option<Buffer> {
    use crate::merman::core::color::DiagramRgba;
    let to_d = |c: Color| DiagramRgba::from_ints(c.r as i32, c.g as i32, c.b as i32, c.a as i32);
    let text_c = to_d(st.fg);
    let muted = if st.mono {
        text_c
    } else {
        to_d(
            st.syntax
                .get("comment")
                .and_then(|s| s.fg)
                .unwrap_or_else(|| border_color(st)),
        )
    };
    let palette = crate::merman::DiagramPalette {
        text: text_c,
        primary: text_c,
        secondary: text_c,
        muted,
        warning: text_c,
        request: text_c,
        response: text_c,
        note: text_c,
        note_background: text_c,
        background: text_c,
        accent_soft: text_c,
        label_background: text_c,
        mono: st.mono,
    };
    let lines = match key {
        Some(key) => crate::merman::render_mermaid_styled_cached(key, text, width, &palette)?,
        None => crate::merman::try_render_mermaid_styled(text, width, &palette)?,
    };
    if lines
        .iter()
        .all(|l| l.iter().all(|r| r.text.trim().is_empty()))
    {
        return None;
    }
    let mut buf = Buffer::new(width as u16, lines.len().max(1) as u16);
    for (y, line) in lines.iter().enumerate() {
        let chunks: Vec<StyledChunk> = line
            .iter()
            .map(|run| StyledChunk {
                text: run.text.clone(),
                fg: run
                    .fg
                    .map(|c| Color::rgba(c.r, c.g, c.b, c.a))
                    .unwrap_or(st.fg),
                bg: run
                    .bg
                    .filter(|c| c.a > 0)
                    .map(|c| Color::rgba(c.r, c.g, c.b, c.a))
                    .unwrap_or(Color::TRANSPARENT),
                attrs: run.attributes.unwrap_or(0),
            })
            .collect();
        buf.draw_chunks(0, y as i32, &chunks, width);
    }
    Some(buf)
}

/// Latex/math fence → terminal-grid buffer, `None` if unparseable.
fn latex_buffer(text: &str, width: usize, st: &MdStyle) -> Option<Buffer> {
    let layout = crate::merman::math::render_latex_display_strict(text)?;
    if layout.width == 0 || layout.height == 0 {
        return None;
    }
    let mut buf = Buffer::new(width as u16, layout.height.max(1) as u16);
    for (y, row) in layout.cells.iter().enumerate() {
        let chunks: Vec<StyledChunk> = row
            .iter()
            .map(|cell| {
                let (ch, style) = match cell {
                    Some(c) => (c.ch.clone(), c.style.clone()),
                    None => (" ".to_string(), None),
                };
                let mut attrs: u8 = 0;
                if style.as_ref().is_some_and(|s| s.bold) {
                    attrs |= attr::BOLD;
                }
                if style.as_ref().is_some_and(|s| s.italic) {
                    attrs |= attr::ITALIC;
                }
                if style.as_ref().is_some_and(|s| s.dim) {
                    attrs |= attr::DIM;
                }
                StyledChunk {
                    text: ch,
                    fg: st.fg,
                    bg: Color::TRANSPARENT,
                    attrs,
                }
            })
            .collect();
        buf.draw_chunks(0, y as i32, &chunks, width);
    }
    Some(buf)
}

pub(super) fn render_code(
    text: &str,
    lang: Option<&str>,
    width: usize,
    st: &MdStyle,
    conceal: bool,
    key: Option<(u64, usize)>,
) -> Buffer {
    if lang.is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
        && let Some(buf) = mermaid_buffer(text, width, st, key)
    {
        return buf;
    }
    if lang.is_some_and(|l| l.eq_ignore_ascii_case("latex") || l.eq_ignore_ascii_case("math"))
        && let Some(buf) = latex_buffer(text, width, st)
    {
        return buf;
    }
    code_block(
        text,
        lang.and_then(info_string_filetype).as_deref(),
        width,
        st,
        conceal,
    )
}

/// A code block (`CodeRenderable` without conceal).
pub fn code_block(
    text: &str,
    filetype: Option<&str>,
    width: usize,
    st: &MdStyle,
    conceal: bool,
) -> Buffer {
    if filetype.is_some_and(|f| f.eq_ignore_ascii_case("mermaid"))
        && let Some(buf) = mermaid_buffer(text, width, st, None)
    {
        return buf;
    }
    if filetype.is_some_and(|f| f.eq_ignore_ascii_case("latex") || f.eq_ignore_ascii_case("math"))
        && let Some(buf) = latex_buffer(text, width, st)
    {
        return buf;
    }
    let hl = filetype
        .map(|f| code_highlights(text, f))
        .unwrap_or_default();
    let chunks = if hl.is_empty() {
        let d = st.syntax.default_style();
        vec![StyledChunk {
            text: text.to_string(),
            fg: d.and_then(|s| s.fg).unwrap_or(st.fg),
            bg: d.and_then(|s| s.bg).unwrap_or(Color::TRANSPARENT),
            attrs: d.map(|s| s.attrs()).unwrap_or(0),
        }]
    } else {
        to_chunks(text, &hl, st.syntax, conceal, None, st.fg)
    };
    text_buffer(&chunks, width, WrapMode::Word)
}

//! ANSI output helpers: cursor moves, colors, attributes, and cell runs.

use crate::mini::cell::{Buffer, Color, Glyph, Intent, attr};
use std::fmt::Write as _;

/// `moveToSplitOutputCursor`.
pub(super) fn move_to_output_cursor(
    out: &mut String,
    render_offset: u32,
    output_column: u32,
    width: u32,
) {
    let width = width.max(1);
    let row = if render_offset > 0 { render_offset } else { 1 };
    let column = if render_offset == 0 || output_column == 0 {
        1
    } else {
        (output_column + 1).min(width)
    };
    let _ = write!(out, "\x1b[{row};{column}H");
}

fn emit_color(out: &mut String, c: Color, background: bool) {
    match c.intent {
        Intent::Default => out.push_str(if background { "\x1b[49m" } else { "\x1b[39m" }),
        _ if background && c.a == 0 => out.push_str("\x1b[49m"),
        Intent::Indexed(slot) => {
            let _ = write!(out, "\x1b[{};5;{slot}m", if background { 48 } else { 38 });
        }
        Intent::Rgb => {
            let _ = write!(
                out,
                "\x1b[{};2;{};{};{}m",
                if background { 48 } else { 38 },
                c.r,
                c.g,
                c.b
            );
        }
    }
}

fn emit_attrs(out: &mut String, a: u8) {
    for (bit, code) in [
        (attr::BOLD, "1"),
        (attr::DIM, "2"),
        (attr::ITALIC, "3"),
        (attr::UNDERLINE, "4"),
        (attr::BLINK, "5"),
        (attr::INVERSE, "7"),
        (attr::HIDDEN, "8"),
        (attr::STRIKETHROUGH, "9"),
    ] {
        if a & bit != 0 {
            let _ = write!(out, "\x1b[{code}m");
        }
    }
}

/// Write cells `[0, end)` of row `y` with SGR runs (reset before each style change).
pub(super) fn write_cells(out: &mut String, buf: &Buffer, y: u16, end: usize) {
    write_cells_with(out, buf, y, end, &|_, _| false);
}

/// [`write_cells`] with the cells `image(x, y)` covers written as plain blanks (a Kitty image shows there).
pub(super) fn write_cells_with(
    out: &mut String,
    buf: &Buffer,
    y: u16,
    end: usize,
    image: &dyn Fn(u16, u16) -> bool,
) {
    let mut cur: Option<(Color, Color, u8)> = None;
    for x in 0..end {
        let cell = buf.get(x as u16, y);
        if cell.glyph == Glyph::Cont {
            continue;
        }
        if image(x as u16, y) {
            out.push_str("\x1b[0m ");
            cur = None;
            continue;
        }
        // Never-drawn cells keep OpenTUI's cleared foreground (white) when serialized.
        let fg = if cell.glyph == Glyph::Empty {
            Color::WHITE
        } else {
            cell.fg
        };
        let key = (fg, cell.bg, cell.attrs);
        if cur != Some(key) {
            out.push_str("\x1b[0m");
            emit_color(out, fg, false);
            emit_color(out, cell.bg, true);
            emit_attrs(out, cell.attrs);
            cur = Some(key);
        }
        match &cell.glyph {
            Glyph::Text(t) => out.push_str(t),
            _ => out.push(' '),
        }
    }
}

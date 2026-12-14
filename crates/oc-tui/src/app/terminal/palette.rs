//! Terminal palette derivation from the theme and rendering of the vt100 screen.

use crate::theme::color::rgb_to_oklch;
use crate::theme::{Rgba, Theme};
use crate::ui::text::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

fn hue_distance(a: f64, b: f64) -> f64 {
    let d = (a - b).abs();
    d.min(360.0 - d)
}

fn terminal_hue(t: &Theme, target: f64) -> Rgba {
    let mut best: Option<(f64, Rgba)> = None;
    for (_, scale) in &t.hues {
        let c = scale[1];
        if c.a == 0 {
            continue;
        }
        let o = rgb_to_oklch(c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0);
        if o.c < 0.03 {
            continue;
        }
        let d = hue_distance(o.h, target);
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, c));
        }
    }
    match best {
        Some((d, c)) if d <= 30.0 => c,
        _ => t.accent(200),
    }
}

/// `terminalPalette`: the 16 ANSI colors derived from the theme.
pub fn terminal_palette(t: &Theme, dark: bool) -> [Rgba; 16] {
    let black = t.hue("neutral", if dark { 800 } else { 200 });
    let white = t.hue("neutral", if dark { 200 } else { 800 });
    let bright_white = t.hue("neutral", if dark { 100 } else { 900 });
    let blue = terminal_hue(t, rgb_to_oklch(0.0, 0.0, 1.0).h);
    let magenta = terminal_hue(t, rgb_to_oklch(1.0, 0.0, 1.0).h);
    let normal = [
        t.text.feedback.error.base,
        t.text.feedback.success.base,
        t.text.feedback.warning.base,
        blue,
        magenta,
        t.text.feedback.info.base,
        white,
    ];
    let mut out = [Rgba::default(); 16];
    out[0] = black;
    out[1..8].copy_from_slice(&normal);
    out[8] = t.text.muted;
    for i in 0..6 {
        out[9 + i] = t.dec(normal[i]);
    }
    out[15] = bright_white;
    out
}

fn map_color(c: vt100::Color, palette: &[Rgba; 16], default: Rgba) -> Color {
    match c {
        // A fully transparent default (`background.raised.base` with alpha 0) leaves the terminal's own
        // background showing (`transparentBackground`).
        vt100::Color::Default => default.tui_or_reset(),
        vt100::Color::Idx(i) if i < 16 => palette[i as usize].tui(),
        vt100::Color::Idx(i) => crate::theme::color::ansi(i as i64).tui(),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

/// Render a vt100 screen into `area`.
pub fn render_screen(
    buf: &mut Buffer,
    area: Rect,
    screen: &vt100::Screen,
    t: &Theme,
    dark: bool,
    show_cursor: bool,
) -> Option<(u16, u16)> {
    let palette = terminal_palette(t, dark);
    let bg_default = t.background.raised.base;
    let (rows, cols) = screen.size();
    for r in 0..rows.min(area.height) {
        for c in 0..cols.min(area.width) {
            let Some(cell) = screen.cell(r, c) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut fgc = map_color(cell.fgcolor(), &palette, t.text.base);
            let mut bgc = map_color(cell.bgcolor(), &palette, bg_default);
            if cell.inverse() {
                std::mem::swap(&mut fgc, &mut bgc);
            }
            let mut st = Style::default().fg(fgc).bg(bgc);
            if cell.bold() {
                st = st.add_modifier(Modifier::BOLD);
            }
            if cell.italic() {
                st = st.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                st = st.add_modifier(Modifier::UNDERLINED);
            }
            let text = cell.contents();
            let text = if text.is_empty() {
                " ".to_string()
            } else {
                text
            };
            put(
                buf,
                area.x + c,
                area.y + r,
                &text,
                st,
                (area.width - c) as usize,
            );
        }
    }
    if show_cursor && !screen.hide_cursor() {
        let (r, c) = screen.cursor_position();
        if r < area.height && c < area.width {
            return Some((area.x + c, area.y + r));
        }
    }
    None
}

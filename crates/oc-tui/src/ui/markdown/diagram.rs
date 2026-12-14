//! Mermaid and LaTeX fences rendered as diagrams through `crate::merman`, themed with the
//! upstream diagram palette.

use super::MdOpts;
use crate::ui::text::Seg;
use ratatui::style::{Modifier, Style};

/// Diagram palette following upstream `palette.ts` (`resolveOpenCodeDiagramPalette`):
/// secondary/muted are text→subdued blends, accent from categorical[3].
fn diagram_palette(o: &MdOpts) -> crate::merman::DiagramPalette {
    use crate::merman::core::color::{DiagramRgba, blend_color_some};
    let to_d = |c: crate::theme::Rgba| {
        DiagramRgba::from_ints(c.r as i32, c.g as i32, c.b as i32, c.a as i32)
    };
    if o.mono {
        let fg = to_d(o.fg);
        return crate::merman::DiagramPalette {
            text: fg,
            primary: fg,
            secondary: fg,
            muted: fg,
            warning: fg,
            request: fg,
            response: fg,
            note: fg,
            note_background: fg,
            background: fg,
            accent_soft: fg,
            label_background: fg,
            mono: true,
        };
    }
    let t = o.theme;
    let text = to_d(t.text.base);
    let subdued = to_d(t.text.muted);
    let secondary = blend_color_some(text, subdued, 0.5);
    let muted = blend_color_some(text, subdued, 0.7);
    let bg = to_d(t.background.base);
    let dark = t.mode != Some(crate::theme::Mode::Light);
    let accent_soft = to_d(t.categorical(3, if dark { 300 } else { 700 }));
    crate::merman::DiagramPalette {
        text,
        primary: text,
        secondary,
        muted,
        warning: to_d(t.text.feedback.info.base),
        request: to_d(t.text.feedback.success.base),
        response: to_d(t.text.feedback.warning.base),
        note: text,
        note_background: blend_color_some(bg, subdued, 0.25),
        background: bg,
        accent_soft,
        label_background: DiagramRgba { a: 20, ..text },
        mono: false,
    }
}

pub(super) fn mermaid_diagram_lines(
    code: &str,
    available: usize,
    o: &MdOpts,
    base: Style,
    key: (u64, usize),
) -> Option<Vec<Vec<Seg>>> {
    let palette = diagram_palette(o);
    // Streaming: a broken replacement fence keeps the block's last good diagram
    // (`merman/src/markdown.ts` `lastGood`), instead of flickering to the raw fence.
    let lines = crate::merman::render_mermaid_styled_cached(key, code, available, &palette)?;
    if lines
        .iter()
        .all(|l| l.iter().all(|r| r.text.trim().is_empty()))
    {
        return None;
    }
    Some(
        lines
            .into_iter()
            .map(|line| {
                line.into_iter()
                    .map(|run| {
                        let mut style = base;
                        if let Some(fg) = run.fg {
                            style = style.fg(ratatui::style::Color::Rgb(fg.r, fg.g, fg.b));
                        }
                        if let Some(bg) = run.bg
                            && bg.a > 0
                        {
                            style = style.bg(ratatui::style::Color::Rgb(bg.r, bg.g, bg.b));
                        }
                        if let Some(a) = run.attributes {
                            if a & crate::merman::flowchart::style::text_attributes::BOLD != 0 {
                                style = style.add_modifier(Modifier::BOLD);
                            }
                            if a & crate::merman::flowchart::style::text_attributes::ITALIC != 0 {
                                style = style.add_modifier(Modifier::ITALIC);
                            }
                        }
                        Seg::new(run.text, style)
                    })
                    .collect()
            })
            .collect(),
    )
}

/// Latex/mathematics fence → styled lines (upstream `latex/markdown.ts` chunk styling).
pub(super) fn latex_diagram_lines(code: &str, o: &MdOpts, base: Style) -> Option<Vec<Vec<Seg>>> {
    let layout = crate::merman::math::render_latex_display_strict(code)?;
    let text_fg = if o.mono { o.fg } else { o.theme.markdown.text };
    let subdued_fg = if o.mono { o.fg } else { o.theme.text.muted };
    let mut out: Vec<Vec<Seg>> = Vec::new();
    for row in &layout.cells {
        let mut segs: Vec<Seg> = Vec::new();
        let mut col = 0usize;
        while col < row.len() {
            let cell = row[col].as_ref();
            let ch = cell
                .map(|c| c.ch.clone())
                .unwrap_or_else(|| " ".to_string());
            let wide = crate::merman::math::types::cell_width(&ch) > 1;
            let structure = is_math_structure_glyph(&ch);
            let mut style = base.fg(if structure && !o.mono {
                subdued_fg.tui()
            } else {
                text_fg.tui()
            });
            let bold = cell.is_some_and(|c| c.style.as_ref().is_some_and(|s| s.bold))
                || is_math_relation_glyph(&ch);
            if bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            if cell.is_some_and(|c| c.style.as_ref().is_some_and(|s| s.italic)) {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if cell.is_some_and(|c| c.style.as_ref().is_some_and(|s| s.dim)) {
                style = style.add_modifier(Modifier::DIM);
            }
            segs.push(Seg::new(ch, style));
            col += 1;
            if wide {
                col += 1;
            }
        }
        out.push(segs);
    }
    if out
        .iter()
        .all(|l| l.iter().all(|s| s.text.trim().is_empty()))
    {
        return None;
    }
    Some(out)
}

fn is_math_structure_glyph(ch: &str) -> bool {
    matches!(ch, "(" | ")" | "[" | "]" | "{" | "}" | "|" | "√")
        || ch.chars().next().is_some_and(|c| {
            ('\u{239b}'..='\u{23ad}').contains(&c) || ('\u{2500}'..='\u{257f}').contains(&c)
        })
}
fn is_math_relation_glyph(ch: &str) -> bool {
    matches!(ch, "=" | "<" | ">" | "≠" | "≡" | "≤" | "≥" | "≈")
}

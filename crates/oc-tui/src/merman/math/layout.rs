//! Port of upstream `packages/latex/src/layout.ts`.
mod boxes;
mod matrix;
mod scripts;
mod spacing;
mod structures;

use super::types::*;

use boxes::{blank, hpack, text_box};
use matrix::{layout_delimited, layout_matrix};
pub use scripts::{script_text, simple_node_text};
use spacing::{needs_math_space, next_significant_role, node_role, normalize_binary_role};
use structures::{
    layout_accent, layout_brace, layout_fraction, layout_over_under, layout_root, layout_scripts,
};

#[derive(Clone, Debug)]
struct BoxData {
    width: i32,
    height: i32,
    baseline: i32,
    cells: Vec<Vec<Option<MathCell>>>,
}

#[derive(Clone, Debug)]
struct LayoutContext {
    display_mode: bool,
    compact_scripts: bool,
    inline: bool,
    style: Option<MathStyle>,
    variant: Option<MathVariant>,
}

pub fn layout_math(node: &MathNode, options: &RenderLatexOptions) -> MathLayoutData {
    let context = LayoutContext {
        display_mode: options.display_mode.unwrap_or(true),
        compact_scripts: options.compact_scripts.unwrap_or(true),
        inline: options.inline.unwrap_or(false),
        style: options.color.as_ref().map(|c| MathStyle {
            color: Some(c.clone()),
            ..Default::default()
        }),
        variant: None,
    };
    let b = layout_node(node, &context);
    MathLayoutData {
        width: b.width,
        height: b.height,
        baseline: b.baseline,
        cells: b.cells,
    }
}

fn layout_node(node: &MathNode, ctx: &LayoutContext) -> BoxData {
    match node {
        MathNode::Row(body) => layout_row(body, ctx),
        MathNode::Symbol { value, .. } | MathNode::Text(value) => {
            text_box(&apply_variant(value, ctx.variant), ctx.style.clone())
        }
        MathNode::Operator { value, .. } => {
            text_box(&apply_variant(value, ctx.variant), ctx.style.clone())
        }
        MathNode::Space(w) => blank(*w, 1, 0),
        MathNode::Fraction {
            numerator,
            denominator,
            bar,
            numerator_align,
        } => layout_fraction(numerator, denominator, *bar, *numerator_align, ctx),
        MathNode::Root { body, index } => layout_root(body, index.as_deref(), ctx),
        MathNode::Scripts {
            base,
            superscript,
            subscript,
        } => layout_scripts(base, superscript.as_deref(), subscript.as_deref(), ctx),
        MathNode::Delimited { left, body, right } => layout_delimited(left, body, right, ctx),
        MathNode::Matrix {
            rows,
            environment,
            columns,
        } => layout_matrix(rows, *environment, columns.as_deref(), ctx),
        MathNode::Brace { body, over } => layout_brace(body, *over, ctx),
        MathNode::Accent { accent, body } => layout_accent(*accent, body, ctx),
        MathNode::Variant { variant, body } => layout_node(body, &with_variant(ctx, *variant)),
        MathNode::OverUnder { base, over, under } => {
            layout_over_under(base, over.as_deref(), under.as_deref(), ctx)
        }
        MathNode::Color { color, body } => {
            let mut c2 = ctx.clone();
            let mut st = c2.style.clone().unwrap_or_default();
            st.color = Some(color.clone());
            c2.style = Some(st);
            layout_node(body, &c2)
        }
    }
}

fn layout_row(nodes: &[MathNode], ctx: &LayoutContext) -> BoxData {
    if nodes.is_empty() {
        return blank(0, 1, 0);
    }
    let mut boxes: Vec<BoxData> = Vec::new();
    let mut previous_role: Option<SymbolRole> = None;
    for (index, node) in nodes.iter().enumerate() {
        let raw_role = node_role(node);
        let role = normalize_binary_role(
            raw_role,
            previous_role,
            next_significant_role(nodes, index + 1),
        );
        if needs_math_space(previous_role, role, boxes.len()) {
            boxes.push(blank(1, 1, 0));
        }
        boxes.push(layout_node(node, ctx));
        if !matches!(node, MathNode::Space(_)) {
            previous_role = Some(role.unwrap_or(SymbolRole::Ordinary));
        }
    }
    hpack(&boxes)
}

fn with_variant(ctx: &LayoutContext, variant: MathVariant) -> LayoutContext {
    let mut style = ctx.style.clone().unwrap_or_default();
    match variant {
        MathVariant::Bold => style.bold = true,
        MathVariant::Italic => style.italic = true,
        _ => {}
    }
    LayoutContext {
        variant: Some(variant),
        style: Some(style),
        ..ctx.clone()
    }
}

fn apply_variant(value: &str, variant: Option<MathVariant>) -> String {
    let Some(variant) = variant else {
        return value.to_string();
    };
    match variant {
        MathVariant::Normal | MathVariant::Bold | MathVariant::Italic => value.to_string(),
        _ => {
            let exceptions: &[(&str, &str)] = match variant {
                MathVariant::DoubleStruck => &[
                    ("C", "ℂ"),
                    ("H", "ℍ"),
                    ("N", "ℕ"),
                    ("P", "ℙ"),
                    ("Q", "ℚ"),
                    ("R", "ℝ"),
                    ("Z", "ℤ"),
                ],
                MathVariant::Script => &[
                    ("B", "ℬ"),
                    ("E", "ℰ"),
                    ("F", "ℱ"),
                    ("H", "ℋ"),
                    ("I", "ℐ"),
                    ("L", "ℒ"),
                    ("M", "ℳ"),
                    ("R", "ℛ"),
                    ("e", "ℯ"),
                    ("g", "ℊ"),
                    ("o", "ℴ"),
                ],
                MathVariant::Fraktur => {
                    &[("C", "ℭ"), ("H", "ℌ"), ("I", "ℑ"), ("R", "ℜ"), ("Z", "ℨ")]
                }
                _ => &[],
            };
            let ranges: Option<(u32, u32, Option<u32>)> = match variant {
                MathVariant::DoubleStruck => Some((0x1d538, 0x1d552, Some(0x1d7d8))),
                MathVariant::Script => Some((0x1d49c, 0x1d4b6, None)),
                MathVariant::Fraktur => Some((0x1d504, 0x1d51e, None)),
                MathVariant::Sans => Some((0x1d5a0, 0x1d5ba, Some(0x1d7e2))),
                MathVariant::Monospace => Some((0x1d670, 0x1d68a, Some(0x1d7f6))),
                _ => None,
            };
            let Some((upper, lower, digit)) = ranges else {
                return value.to_string();
            };
            value
                .chars()
                .map(|ch| {
                    if let Some((_, rep)) = exceptions
                        .iter()
                        .find(|(k, _)| *k == ch.to_string().as_str())
                    {
                        return rep.to_string();
                    }
                    let code = ch as u32;
                    if (65..=90).contains(&code) {
                        char::from_u32(upper + code - 65).unwrap_or(ch).to_string()
                    } else if (97..=122).contains(&code) {
                        char::from_u32(lower + code - 97).unwrap_or(ch).to_string()
                    } else if let Some(d) = digit
                        && (48..=57).contains(&code)
                    {
                        char::from_u32(d + code - 48).unwrap_or(ch).to_string()
                    } else {
                        ch.to_string()
                    }
                })
                .collect()
        }
    }
}

//! Layout of fractions, roots, scripts, over/under constructs, braces and accents.

use super::boxes::{blank, draw_horizontal, hpack, overlay, set_cell, text_box};
use super::scripts::{script_text, simple_node_text};
use super::{BoxData, LayoutContext, layout_node};
use crate::merman::math::types::*;

pub(super) fn layout_fraction(
    num_node: &MathNode,
    den_node: &MathNode,
    bar: bool,
    align: Option<NumeratorAlign>,
    ctx: &LayoutContext,
) -> BoxData {
    let numerator = layout_node(num_node, ctx);
    let denominator = layout_node(den_node, ctx);
    let width = numerator.width.max(denominator.width) + 2;
    let gap = 1;
    let height = numerator.height + denominator.height + gap;
    let baseline = numerator.height;
    let mut result = blank(width, height, baseline);
    let numerator_x = match align {
        Some(NumeratorAlign::Left) => 1,
        Some(NumeratorAlign::Right) => width - numerator.width - 1,
        None => (width - numerator.width) / 2,
    };
    overlay(&mut result, &numerator, numerator_x, 0);
    if bar {
        draw_horizontal(
            &mut result,
            numerator.height,
            0,
            width,
            "─",
            ctx.style.clone(),
        );
    }
    overlay(
        &mut result,
        &denominator,
        (width - denominator.width) / 2,
        numerator.height + gap,
    );
    result
}

pub(super) fn layout_root(
    body_node: &MathNode,
    index_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let body = layout_node(body_node, ctx);
    let index = index_node.map(|n| layout_node(n, ctx));
    let index_width = index.as_ref().map(|i| (i.width - 1).max(0)).unwrap_or(0);
    let top = (index.as_ref().map(|i| i.height).unwrap_or(1) - 1).max(0);
    let body_x = index_width + 2;
    let width = body_x + body.width;
    let height = top + body.height + 1;
    let baseline = top + body.baseline + 1;
    let mut result = blank(width, height, baseline);
    set_cell(&mut result, body_x - 1, top, "╭", ctx.style.clone());
    draw_horizontal(&mut result, top, body_x, body.width, "─", ctx.style.clone());
    for y in top + 1..height - 1 {
        set_cell(&mut result, body_x - 1, y, "│", ctx.style.clone());
    }
    set_cell(&mut result, body_x - 2, height - 1, "╰", ctx.style.clone());
    set_cell(&mut result, body_x - 1, height - 1, "╯", ctx.style.clone());
    overlay(&mut result, &body, body_x, top + 1);
    if let Some(idx) = &index {
        overlay(&mut result, idx, 0, 0);
    }
    result
}

pub(super) fn layout_scripts(
    base_node: &MathNode,
    sup_node: Option<&MathNode>,
    sub_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let keep_script = |n: &&MathNode| simple_node_text(n).is_none_or(|s| !s.is_empty());
    let superscript_node = sup_node.filter(|n| keep_script(n));
    let subscript_node = sub_node.filter(|n| keep_script(n));
    let base_is_limits_op =
        matches!(base_node, MathNode::Operator { limits: true, .. }) && ctx.display_mode;
    let base_is_brace = matches!(base_node, MathNode::Brace { .. });
    if base_is_brace || base_is_limits_op {
        return layout_over_under(base_node, superscript_node, subscript_node, ctx);
    }
    let base = layout_node(base_node, ctx);
    if ctx.compact_scripts && base.height == 1 {
        let superscript = superscript_node
            .and_then(|n| script_text(n, true, ctx.inline))
            .unwrap_or_default();
        let subscript = subscript_node
            .and_then(|n| script_text(n, false, ctx.inline))
            .unwrap_or_default();
        let sup_ok = superscript_node.is_none()
            || script_text(
                superscript_node.expect("checked is_none just before"),
                true,
                ctx.inline,
            )
            .is_some();
        let sub_ok = subscript_node.is_none()
            || script_text(
                subscript_node.expect("checked is_none just before"),
                false,
                ctx.inline,
            )
            .is_some();
        if sup_ok && sub_ok {
            return hpack(&[
                base,
                text_box(&format!("{superscript}{subscript}"), ctx.style.clone()),
            ]);
        }
    }
    let superscript = superscript_node.map(|n| layout_node(n, ctx));
    let subscript = subscript_node.map(|n| layout_node(n, ctx));
    let script_w = superscript
        .as_ref()
        .map(|b| b.width)
        .unwrap_or(0)
        .max(subscript.as_ref().map(|b| b.width).unwrap_or(0));
    let top_h = superscript.as_ref().map(|b| b.height).unwrap_or(0);
    let bottom_h = subscript.as_ref().map(|b| b.height).unwrap_or(0);
    let width = base.width + script_w;
    let height = top_h + base.height + bottom_h;
    let baseline = top_h + base.baseline;
    let mut result = blank(width, height, baseline);
    overlay(&mut result, &base, 0, top_h);
    if let Some(s) = &superscript {
        overlay(&mut result, s, base.width, 0);
    }
    if let Some(s) = &subscript {
        overlay(&mut result, s, base.width, top_h + base.height);
    }
    result
}

pub(super) fn layout_over_under(
    base_node: &MathNode,
    over_node: Option<&MathNode>,
    under_node: Option<&MathNode>,
    ctx: &LayoutContext,
) -> BoxData {
    let base = layout_node(base_node, ctx);
    let over = over_node.map(|n| layout_node(n, ctx));
    let under = under_node.map(|n| layout_node(n, ctx));
    let width = base
        .width
        .max(over.as_ref().map(|b| b.width).unwrap_or(0))
        .max(under.as_ref().map(|b| b.width).unwrap_or(0));
    let over_h = over.as_ref().map(|b| b.height).unwrap_or(0);
    let height = over_h + base.height + under.as_ref().map(|b| b.height).unwrap_or(0);
    let baseline = over_h + base.baseline;
    let mut result = blank(width, height, baseline);
    if let Some(o) = &over {
        overlay(&mut result, o, (width - o.width) / 2, 0);
    }
    overlay(&mut result, &base, (width - base.width) / 2, over_h);
    if let Some(u) = &under {
        overlay(&mut result, u, (width - u.width) / 2, over_h + base.height);
    }
    result
}

pub(super) fn layout_brace(body_node: &MathNode, over: bool, ctx: &LayoutContext) -> BoxData {
    let body = layout_node(body_node, ctx);
    let width = 3.max(body.width);
    let mut result = blank(
        width,
        body.height + 1,
        body.baseline + if over { 1 } else { 0 },
    );
    let y = if over { 0 } else { body.height };
    overlay(
        &mut result,
        &body,
        (width - body.width) / 2,
        if over { 1 } else { 0 },
    );
    draw_horizontal(&mut result, y, 0, width, "─", ctx.style.clone());
    set_cell(
        &mut result,
        0,
        y,
        if over { "╭" } else { "╰" },
        ctx.style.clone(),
    );
    set_cell(
        &mut result,
        width - 1,
        y,
        if over { "╮" } else { "╯" },
        ctx.style.clone(),
    );
    set_cell(
        &mut result,
        (width - 1) / 2,
        y,
        if over { "┴" } else { "┬" },
        ctx.style.clone(),
    );
    result
}

pub(super) fn layout_accent(
    accent: AccentKind,
    body_node: &MathNode,
    ctx: &LayoutContext,
) -> BoxData {
    let body = layout_node(body_node, ctx);
    if accent == AccentKind::Underline {
        let mut result = blank(body.width, body.height + 1, body.baseline);
        overlay(&mut result, &body, 0, 0);
        draw_horizontal(
            &mut result,
            body.height,
            0,
            body.width,
            "─",
            ctx.style.clone(),
        );
        return result;
    }
    let mut result = blank(body.width, body.height + 1, body.baseline + 1);
    overlay(&mut result, &body, 0, 1);
    let mark = match accent {
        AccentKind::Hat | AccentKind::Widehat => {
            if body.width == 1 {
                "^"
            } else {
                "⌢"
            }
        }
        AccentKind::Bar | AccentKind::Overline => "─",
        AccentKind::Vec => "→",
        AccentKind::Tilde => "~",
        AccentKind::Dot => "·",
        AccentKind::Ddot => "¨",
        AccentKind::Underline => unreachable!(),
    };
    if matches!(accent, AccentKind::Bar | AccentKind::Overline) {
        draw_horizontal(&mut result, 0, 0, body.width, mark, ctx.style.clone());
    } else {
        set_cell(
            &mut result,
            ((body.width - cell_width(mark)) / 2).max(0),
            0,
            mark,
            ctx.style.clone(),
        );
    }
    result
}

//! Port of upstream `packages/latex/src/inline.ts`.
use super::layout::{layout_math, script_text, simple_node_text};
use super::parser::parse_latex;
use super::types::*;
use unicode_segmentation::UnicodeSegmentation;

pub fn render_inline_latex(source: &str) -> Result<MathLayoutData, LatexParseError> {
    if source.trim().is_empty() {
        return Err(LatexParseError {
            message: "Inline math is empty".into(),
            position: 0,
        });
    }
    let opts = ParseOptions {
        strict: true,
        ..Default::default()
    };
    let node = parse_latex(source, &opts).map_err(|e| {
        if let Some(le) = e.downcast_ref::<LatexParseError>() {
            le.clone()
        } else {
            LatexParseError {
                message: e.to_string(),
                position: 0,
            }
        }
    })?;
    let linear = linear_node(&node);
    let ropts = RenderLatexOptions {
        display_mode: Some(false),
        inline: Some(true),
        ..Default::default()
    };
    let layout = layout_math(&linear, &ropts);
    if layout.height != 1 || layout.width == 0 {
        return Err(LatexParseError {
            message: "Inline math needs one non-empty row".into(),
            position: 0,
        });
    }
    Ok(layout)
}

pub fn inline_latex_text(source: &str) -> Option<String> {
    match render_inline_latex(source) {
        Ok(l) => Some(l.to_string()),
        Err(_) => None,
    }
}

pub fn linear_node(node: &MathNode) -> MathNode {
    match node {
        MathNode::Row(body) => MathNode::Row(body.iter().map(linear_node).collect()),
        MathNode::Fraction {
            numerator,
            denominator,
            bar,
            ..
        } => {
            if *bar {
                MathNode::Row(vec![
                    group_node(linear_node(numerator)),
                    sym("/"),
                    group_node(linear_node(denominator)),
                ])
            } else {
                MathNode::Row(vec![
                    linear_node(numerator),
                    MathNode::Space(1),
                    linear_node(denominator),
                ])
            }
        }
        MathNode::Root { body, index } => MathNode::Row(vec![
            radical(index.as_deref().map(linear_node)),
            group_node(linear_node(body)),
        ]),
        MathNode::Scripts {
            base,
            superscript,
            subscript,
        } => linear_scripts(
            linear_node(base),
            superscript.as_deref().map(linear_node),
            subscript.as_deref().map(linear_node),
        ),
        MathNode::OverUnder { base, over, under } => linear_scripts(
            linear_node(base),
            over.as_deref().map(linear_node),
            under.as_deref().map(linear_node),
        ),
        MathNode::Delimited { left, body, right } => MathNode::Delimited {
            left: left.clone(),
            body: Box::new(linear_node(body)),
            right: right.clone(),
        },
        MathNode::Matrix {
            rows, environment, ..
        } => linear_matrix(rows, *environment),
        MathNode::Brace { body, .. } => linear_node(body),
        MathNode::Accent { accent, body } => match marked_node(body, &mark(*accent, body)) {
            Some(m) => m,
            None => MathNode::Row(vec![group_node(linear_node(body)), sym(spacing(*accent))]),
        },
        MathNode::Variant { variant, body } => MathNode::Variant {
            variant: *variant,
            body: Box::new(linear_node(body)),
        },
        MathNode::Color { color, body } => MathNode::Color {
            color: color.clone(),
            body: Box::new(linear_node(body)),
        },
        MathNode::Operator { value, .. } => MathNode::Operator {
            value: value.clone(),
            limits: false,
        },
        other => other.clone(),
    }
}

fn linear_scripts(base: MathNode, sup: Option<MathNode>, sub: Option<MathNode>) -> MathNode {
    let compact = |n: &Option<MathNode>, is_sup: bool| -> bool {
        match n {
            None => true,
            Some(node) => script_text(node, is_sup, true).is_some(),
        }
    };
    if compact(&sup, true) && compact(&sub, false) {
        return MathNode::Scripts {
            base: Box::new(base),
            superscript: sup.map(Box::new),
            subscript: sub.map(Box::new),
        };
    }
    let mut body: Vec<MathNode> = vec![base];
    for (value, script) in [("_", sub), ("^", sup)] {
        if let Some(s) = script {
            body.push(MathNode::Symbol {
                value: value.to_string(),
                role: Some(SymbolRole::Punctuation),
            });
            body.push(group_node(s));
        }
    }
    MathNode::Row(body)
}

fn radical(index: Option<MathNode>) -> MathNode {
    let Some(index) = index else {
        return sym("√");
    };
    if let Some(text) = script_text(&index, true, true) {
        match text.as_str() {
            "³" => return sym("∛"),
            "⁴" => return sym("∜"),
            _ => return sym(&format!("{text}√")),
        }
    }
    MathNode::Row(vec![group_node(index), sym("√")])
}

fn linear_matrix(rows: &[Vec<MathNode>], env: MatrixEnvironment) -> MathNode {
    let aligned = matches!(
        env,
        MatrixEnvironment::Aligned
            | MatrixEnvironment::Align
            | MatrixEnvironment::Gathered
            | MatrixEnvironment::Gather
    );
    let mut body: Vec<MathNode> = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        if ri > 0 {
            body.push(MathNode::Symbol {
                value: ";".into(),
                role: Some(SymbolRole::Punctuation),
            });
            body.push(MathNode::Space(1));
        }
        for (ci, cell) in row.iter().enumerate() {
            if ci > 0 && !aligned {
                body.push(MathNode::Symbol {
                    value: ",".into(),
                    role: Some(SymbolRole::Punctuation),
                });
                body.push(MathNode::Space(1));
            }
            let value = linear_node(cell);
            if let MathNode::Row(inner) = &value
                && aligned
            {
                body.extend(inner.iter().cloned());
            } else {
                body.push(value);
            }
        }
    }
    let pair: Option<(&str, &str)> = match env {
        MatrixEnvironment::Pmatrix => Some(("(", ")")),
        MatrixEnvironment::Bmatrix => Some(("[", "]")),
        MatrixEnvironment::BMatrixCap => Some(("{", "}")),
        MatrixEnvironment::Vmatrix => Some(("│", "│")),
        MatrixEnvironment::VMatrixCap => Some(("║", "║")),
        MatrixEnvironment::Cases => Some(("{", "")),
        _ => None,
    };
    let content = MathNode::Row(body);
    match pair {
        Some((l, r)) => MathNode::Delimited {
            left: l.to_string(),
            body: Box::new(content),
            right: r.to_string(),
        },
        None => content,
    }
}

fn group_node(node: MathNode) -> MathNode {
    let several = match &node {
        MathNode::Row(body) => {
            body.iter()
                .filter(|c| !matches!(c, MathNode::Space(_)))
                .count()
                > 1
        }
        MathNode::Variant { body, .. } | MathNode::Color { body, .. } => {
            matches!(&**body, MathNode::Row(_))
        }
        _ => false,
    };
    if several {
        MathNode::Delimited {
            left: "(".into(),
            body: Box::new(node),
            right: ")".into(),
        }
    } else {
        node
    }
}

fn sym(v: &str) -> MathNode {
    MathNode::Symbol {
        value: v.to_string(),
        role: Some(SymbolRole::Ordinary),
    }
}

fn marked_node(node: &MathNode, combining: &str) -> Option<MathNode> {
    match node {
        MathNode::Symbol { value, role } => {
            let marked: String = value
                .graphemes(true)
                .map(|g| format!("{g}{combining}"))
                .collect();
            Some(MathNode::Symbol {
                value: marked,
                role: *role,
            })
        }
        MathNode::Text(value) => {
            let marked: String = value
                .graphemes(true)
                .map(|g| format!("{g}{combining}"))
                .collect();
            Some(MathNode::Text(marked))
        }
        MathNode::Row(body) => {
            let mut out = Vec::new();
            for c in body {
                out.push(marked_node(c, combining)?);
            }
            Some(MathNode::Row(out))
        }
        MathNode::Variant { variant, body } => {
            marked_node(body, combining).map(|b| MathNode::Variant {
                variant: *variant,
                body: Box::new(b),
            })
        }
        MathNode::Color { color, body } => marked_node(body, combining).map(|b| MathNode::Color {
            color: color.clone(),
            body: Box::new(b),
        }),
        _ => None,
    }
}

fn mark(accent: AccentKind, body: &MathNode) -> &'static str {
    match accent {
        AccentKind::Hat | AccentKind::Widehat => "\u{302}",
        AccentKind::Bar => {
            if matches!(body, MathNode::Symbol { value, .. } if value.graphemes(true).count() == 1)
            {
                "\u{304}"
            } else {
                "\u{305}"
            }
        }
        AccentKind::Overline => "\u{305}",
        AccentKind::Underline => "\u{332}",
        AccentKind::Vec => "\u{20d7}",
        AccentKind::Tilde => "\u{303}",
        AccentKind::Dot => "\u{307}",
        AccentKind::Ddot => "\u{308}",
    }
}
fn spacing(accent: AccentKind) -> &'static str {
    match accent {
        AccentKind::Hat | AccentKind::Widehat => "^",
        AccentKind::Bar | AccentKind::Overline => "‾",
        AccentKind::Underline => "_",
        AccentKind::Vec => "→",
        AccentKind::Tilde => "~",
        AccentKind::Dot => "˙",
        AccentKind::Ddot => "¨",
    }
}

pub fn _simple(node: &MathNode) -> Option<String> {
    simple_node_text(node)
}

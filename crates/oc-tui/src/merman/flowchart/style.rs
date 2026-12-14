//! Port of upstream `flowchart/style.ts`.
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::{DiagramRgba, create_color_ramp_theme, rgba};

pub mod text_attributes {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 4;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FlowchartCellMetadata {
    pub attributes: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowchartCellStyle {
    Node,
    NodeBorder,
    Database,
    DatabaseBorder,
    Edge,
    Label,
    Group,
    GroupLabel,
    NodeEdgeFade(i32),
    DatabaseEdgeFade(i32),
}

pub type FlowchartGrid = DiagramCanvas<FlowchartCellStyle, FlowchartCellMetadata>;

pub const DEFAULT_THEME_RGB: [(FlowchartCellStyle, [i32; 3]); 8] = [
    (FlowchartCellStyle::Node, [228, 239, 232]),
    (FlowchartCellStyle::NodeBorder, [141, 163, 151]),
    (FlowchartCellStyle::Database, [228, 239, 232]),
    (FlowchartCellStyle::DatabaseBorder, [141, 163, 151]),
    (FlowchartCellStyle::Edge, [134, 225, 200]),
    (FlowchartCellStyle::Label, [134, 225, 200]),
    (FlowchartCellStyle::Group, [76, 99, 89]),
    (FlowchartCellStyle::GroupLabel, [76, 99, 89]),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct FlowchartStyleColors {
    pub node: Option<DiagramRgba>,
    pub node_border: Option<DiagramRgba>,
    pub database: Option<DiagramRgba>,
    pub database_border: Option<DiagramRgba>,
    pub edge: Option<DiagramRgba>,
    pub label: Option<DiagramRgba>,
    pub group: Option<DiagramRgba>,
    pub group_label: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedFlowchartStyleColors {
    pub node: DiagramRgba,
    pub node_border: DiagramRgba,
    pub database: DiagramRgba,
    pub database_border: DiagramRgba,
    pub edge: DiagramRgba,
    pub label: DiagramRgba,
    pub group: DiagramRgba,
    pub group_label: DiagramRgba,
    pub node_edge_fade: [DiagramRgba; 5],
    pub database_edge_fade: [DiagramRgba; 5],
}
impl ResolvedFlowchartStyleColors {
    pub fn color_for(&self, s: FlowchartCellStyle) -> DiagramRgba {
        match s {
            FlowchartCellStyle::Node => self.node,
            FlowchartCellStyle::NodeBorder => self.node_border,
            FlowchartCellStyle::Database => self.database,
            FlowchartCellStyle::DatabaseBorder => self.database_border,
            FlowchartCellStyle::Edge => self.edge,
            FlowchartCellStyle::Label => self.label,
            FlowchartCellStyle::Group => self.group,
            FlowchartCellStyle::GroupLabel => self.group_label,
            FlowchartCellStyle::NodeEdgeFade(st) => {
                self.node_edge_fade[(st.clamp(1, 5) - 1) as usize]
            }
            FlowchartCellStyle::DatabaseEdgeFade(st) => {
                self.database_edge_fade[(st.clamp(1, 5) - 1) as usize]
            }
        }
    }
}

fn default_for(s: FlowchartCellStyle) -> DiagramRgba {
    for (c, r) in DEFAULT_THEME_RGB {
        if c == s {
            return rgba(r);
        }
    }
    rgba([0, 0, 0])
}

pub fn resolve_flowchart_style_colors(
    colors: &FlowchartStyleColors,
) -> ResolvedFlowchartStyleColors {
    let node = colors
        .node
        .unwrap_or_else(|| default_for(FlowchartCellStyle::Node));
    let nb = colors
        .node_border
        .unwrap_or_else(|| default_for(FlowchartCellStyle::NodeBorder));
    let db = colors
        .database
        .unwrap_or_else(|| default_for(FlowchartCellStyle::Database));
    let dbb = colors
        .database_border
        .unwrap_or_else(|| default_for(FlowchartCellStyle::DatabaseBorder));
    let edge = colors
        .edge
        .unwrap_or_else(|| default_for(FlowchartCellStyle::Edge));
    let group = colors
        .group
        .unwrap_or_else(|| default_for(FlowchartCellStyle::Group));
    let nr = create_color_ramp_theme(nb, edge, 5);
    let dr = create_color_ramp_theme(dbb, edge, 5);
    ResolvedFlowchartStyleColors {
        node,
        node_border: nb,
        database: db,
        database_border: dbb,
        edge,
        label: colors
            .label
            .unwrap_or_else(|| default_for(FlowchartCellStyle::Label)),
        group,
        group_label: colors
            .group_label
            .or(colors.group)
            .unwrap_or_else(|| default_for(FlowchartCellStyle::GroupLabel)),
        node_edge_fade: [nr[0], nr[1], nr[2], nr[3], nr[4]],
        database_edge_fade: [dr[0], dr[1], dr[2], dr[3], dr[4]],
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledTextRun {
    pub text: String,
    pub style: Option<FlowchartCellStyle>,
    pub fg: Option<DiagramRgba>,
    pub bg: Option<DiagramRgba>,
    pub attributes: Option<u8>,
}

pub fn render_grid_styled_text(
    grid: &FlowchartGrid,
    colors: &ResolvedFlowchartStyleColors,
    backgrounds: &[(FlowchartCellStyle, DiagramRgba)],
) -> Vec<Vec<StyledTextRun>> {
    let bg_for = |s: Option<FlowchartCellStyle>| -> Option<DiagramRgba> {
        let s = s?;
        backgrounds.iter().find(|(x, _)| *x == s).map(|(_, c)| *c)
    };
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |cell| Some(format!("{:?}:{:?}", cell.style, cell.metadata.attributes)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(StyledTextRun {
                    fg: run.style.map(|s| colors.color_for(s)),
                    bg: bg_for(run.style),
                    text: run.text,
                    style: run.style,
                    attributes: run.cell.metadata.attributes,
                })
        },
        &mut || lines.borrow_mut().push(Vec::new()),
        RunKeyMode::Keyed,
        DiagramCanvasTextOptions {
            trim_top: true,
            trim_bottom: true,
        },
    );
    lines.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_group_fallback() {
        let r = resolve_flowchart_style_colors(&FlowchartStyleColors::default());
        assert_eq!(r.node, rgba([228, 239, 232]));
        assert_eq!(r.group_label, rgba([76, 99, 89]));
        let g = DiagramRgba::from_ints(1, 2, 3, 255);
        let r = resolve_flowchart_style_colors(&FlowchartStyleColors {
            group: Some(g),
            ..Default::default()
        });
        assert_eq!(r.group_label, g);
    }
}

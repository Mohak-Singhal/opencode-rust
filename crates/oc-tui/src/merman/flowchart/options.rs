//! Port of upstream `flowchart/options.ts`.
use super::types::FlowchartDirection;
use crate::merman::core::drawing::BorderStyle;

#[derive(Clone, Debug, Default)]
pub struct FlowchartDiagramRenderOptions {
    pub compact: bool,
    pub direction: Option<FlowchartDirection>,
    pub border_style: Option<BorderStyle>,
    pub min_node_gap: Option<i32>,
    pub min_rank_gap: Option<i32>,
    pub layout_max_width: Option<i32>,
}

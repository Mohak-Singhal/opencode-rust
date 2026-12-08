//! Port of upstream `flowchart/render.ts`.
use super::drawing::{FlowchartDrawError, draw_flowchart_diagram_grid};
use super::options::FlowchartDiagramRenderOptions;
use super::parser::parse_mermaid_flowchart_diagram;
use crate::merman::core::canvas::DiagramCanvasTextOptions;
use crate::merman::diagnostics::MermaidSyntaxError;

#[derive(Debug)]
pub enum MermanRenderError {
    Syntax(MermaidSyntaxError),
    Draw(FlowchartDrawError),
}
impl std::fmt::Display for MermanRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => write!(f, "{e}"),
            Self::Draw(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for MermanRenderError {}
impl From<MermaidSyntaxError> for MermanRenderError {
    fn from(e: MermaidSyntaxError) -> Self {
        Self::Syntax(e)
    }
}
impl From<FlowchartDrawError> for MermanRenderError {
    fn from(e: FlowchartDrawError) -> Self {
        Self::Draw(e)
    }
}
pub type Result<T> = std::result::Result<T, MermanRenderError>;

pub fn render_flowchart_diagram(
    content: &str,
    options: &FlowchartDiagramRenderOptions,
) -> Result<String> {
    let diagram = parse_mermaid_flowchart_diagram(content).map_err(MermanRenderError::Syntax)?;
    let grid = draw_flowchart_diagram_grid(&diagram, options).map_err(MermanRenderError::Draw)?;
    Ok(grid.to_string_with(DiagramCanvasTextOptions {
        trim_top: true,
        trim_bottom: true,
    }))
}
pub fn try_render_flowchart_diagram(
    content: &str,
    options: &FlowchartDiagramRenderOptions,
) -> Option<String> {
    render_flowchart_diagram(content, options).ok()
}

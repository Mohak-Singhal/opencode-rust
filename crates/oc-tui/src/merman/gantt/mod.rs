//! Gantt grammar port (upstream `gantt/`).

pub mod drawing;
pub mod parser;
pub mod render_grid;
pub mod style;
pub mod types;

pub use drawing::draw_gantt_diagram_grid;
pub use parser::{is_mermaid_gantt_diagram, parse_mermaid_gantt_diagram};
pub use render_grid::{render_gantt_grid_text, render_gantt_styled};
pub use style::{GanttStyleColors, ResolvedGanttStyleColors, resolve_gantt_style_colors};
pub use types::*;

use crate::merman::core::canvas::DiagramCanvasSizeError;
use crate::merman::diagnostics::MermaidSyntaxError;

#[derive(Debug)]
pub enum GanttRenderError {
    Syntax(MermaidSyntaxError),
    Canvas(DiagramCanvasSizeError),
}
impl std::fmt::Display for GanttRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => write!(f, "{e}"),
            Self::Canvas(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for GanttRenderError {}

pub fn render_gantt_diagram(
    content: &str,
    options: &GanttDiagramRenderOptions,
) -> Result<String, GanttRenderError> {
    let diagram = parse_mermaid_gantt_diagram(content).map_err(GanttRenderError::Syntax)?;
    let grid = draw_gantt_diagram_grid(&diagram, options).map_err(GanttRenderError::Canvas)?;
    Ok(render_gantt_grid_text(&grid))
}
pub fn try_render_gantt_diagram(
    content: &str,
    options: &GanttDiagramRenderOptions,
) -> Option<String> {
    render_gantt_diagram(content, options).ok()
}

#[cfg(test)]
mod tests {
    use super::render_gantt_diagram;
    const SECONDS: &str = "gantt\n  dateFormat s\n  axisFormat %Ss\n  section OLD (blocking)\n  provider.create (Modal sandbox) :crit, 0, 15\n  model streams first token :15, 17\n  section NEW (eager kick)\n  reserve (DB insert) :0, 1\n  model streams first token :0, 2\n  provisioning in background :active, 0, 15\n  model calls bash → spawn runs :15, 16\n  section NEW (pure chat thread)\n  reserve (DB insert) :0, 1\n  model answers, never calls bash :0, 4";
    fn opts() -> crate::merman::gantt::types::GanttDiagramRenderOptions {
        Default::default()
    }
    #[test]
    fn sections_axis_bars() {
        let mut o = opts();
        o.layout_max_width = Some(100);
        let out = render_gantt_diagram(SECONDS, &o).unwrap();
        for needle in [
            "00s",
            "15s",
            "OLD (blocking)",
            "provider.create (Modal sandbox)",
            "model streams first token",
            "NEW (eager kick)",
            "provisioning in background",
            "NEW (pure chat thread)",
            "model answers, never calls bash",
        ] {
            assert!(out.contains(needle), "missing {needle} in:\n{out}");
        }
        assert!(out.contains("\n\nNEW (eager kick)"), "{out}");
        assert!(!out.contains('·'), "{out}");
    }
    #[test]
    fn bar_styles() {
        use crate::merman::gantt::types::*;
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Block);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('█'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Capsule);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('╶'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Points);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('●'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.track = Some(GanttTrack::Dots);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('·'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        assert!(!render_gantt_diagram(SECONDS, &o).unwrap().contains('·'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.endpoints = Some(GanttEndpoints::Points);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('●'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.line = Some(GanttLineStyle::Thin);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('─'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.line = Some(GanttLineStyle::Double);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('═'));
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.line = Some(GanttLineStyle::Dashed);
        assert!(render_gantt_diagram(SECONDS, &o).unwrap().contains('╌'));
        let mut o = opts();
        o.labels = Some(GanttLabelLayout::Tree);
        let out = render_gantt_diagram(SECONDS, &o).unwrap();
        assert!(out.contains("├─ provider.create"), "{out}");
        assert!(out.contains("└─ model streams first token"), "{out}");
        let mut o = opts();
        o.sections = Some(GanttSections::Spaced);
        assert!(
            render_gantt_diagram(SECONDS, &o)
                .unwrap()
                .contains("\n\nNEW (eager kick)")
        );
    }
    #[test]
    fn milestone_glyph_and_sections_only() {
        let out = render_gantt_diagram("gantt\n      dateFormat YYYY-MM-DD\n      task one :first, 2026-08-01, 2d\n      deploy :milestone, after first, 0d", &opts()).unwrap();
        assert!(out.contains('◆'), "{out}");
        assert_eq!(
            render_gantt_diagram("gantt\n section Planning", &opts()).unwrap(),
            "Planning"
        );
    }
    #[test]
    fn track_points_style() {
        use crate::merman::gantt::parser::parse_mermaid_gantt_diagram;
        use crate::merman::gantt::types::*;
        let d = parse_mermaid_gantt_diagram(SECONDS).unwrap();
        let mut o = opts();
        o.style = Some(GanttRenderStyle::Track);
        o.endpoints = Some(GanttEndpoints::Points);
        o.track_tone = Some(GanttTrackTone::Faint);
        let grid = crate::merman::gantt::drawing::draw_gantt_diagram_grid(&d, &o).unwrap();
        let pts: Vec<_> = grid
            .rows()
            .iter()
            .flat_map(|r| r.iter().filter(|c| c.char == "●"))
            .collect();
        assert!(
            pts.iter()
                .all(|c| c.style == Some(GanttCellStyle::TrackFaint))
        );
    }
}

//! Timeline grammar port (upstream `timeline/`).

pub mod drawing;
pub mod parser;
pub mod render_grid;
pub mod style;
pub mod types;

pub use drawing::draw_timeline_diagram_grid;
pub use parser::{is_mermaid_timeline_diagram, parse_mermaid_timeline_diagram};
pub use render_grid::{render_timeline_grid_text, render_timeline_styled};
pub use style::{ResolvedTimelineStyleColors, TimelineStyleColors, resolve_timeline_style_colors};
pub use types::*;

use crate::merman::core::canvas::DiagramCanvasSizeError;
use crate::merman::diagnostics::MermaidSyntaxError;

#[derive(Debug)]
pub enum TimelineRenderError {
    Syntax(MermaidSyntaxError),
    Canvas(DiagramCanvasSizeError),
}
impl std::fmt::Display for TimelineRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => write!(f, "{e}"),
            Self::Canvas(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for TimelineRenderError {}

pub fn render_timeline_diagram(
    content: &str,
    options: &TimelineDiagramRenderOptions,
) -> Result<String, TimelineRenderError> {
    let diagram = parse_mermaid_timeline_diagram(content).map_err(TimelineRenderError::Syntax)?;
    let grid =
        draw_timeline_diagram_grid(&diagram, options).map_err(TimelineRenderError::Canvas)?;
    Ok(render_timeline_grid_text(&grid))
}
pub fn try_render_timeline_diagram(
    content: &str,
    options: &TimelineDiagramRenderOptions,
) -> Option<String> {
    render_timeline_diagram(content, options).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opts() -> TimelineDiagramRenderOptions {
        Default::default()
    }
    #[test]
    fn golden_render() {
        let out = render_timeline_diagram("timeline\n  title Product &amp;<br/>Platform\n  section Foundation<br/>phase\n  2024 : Prototype<br/>ready : First release\n       : Scale &#x2265; 10k", &opts()).unwrap();
        assert_eq!(
            out,
            [
                "           Product &",
                "           Platform",
                "",
                "Foundation ───┐",
                "     phase    │",
                "              │",
                "      2024 ───●  Prototype",
                "              │  ready",
                "              │  First release",
                "              │  Scale ≥ 10k",
                "              │",
            ]
            .join("\n")
        );
    }
    #[test]
    fn vertical_layout_all_headers() {
        for header in ["timeline", "timeline TD", "timeline LR"] {
            let out =
                render_timeline_diagram(&format!("{header}\n  2024 : One\n  2025 : Two"), &opts())
                    .unwrap();
            let i2024 = out.find("2024").unwrap();
            let i2025 = out.find("2025").unwrap();
            assert!(i2024 < i2025, "{out}");
            assert!(out.contains('│') && out.contains('●'), "{out}");
        }
    }
    #[test]
    fn semantic_styles() {
        let grid = draw_timeline_diagram_grid(
            &parse_mermaid_timeline_diagram("timeline\n title Roadmap\n section Now\n 2026 : Ship")
                .unwrap(),
            &opts(),
        )
        .unwrap();
        let mut styles: Vec<TimelineCellStyle> = grid
            .rows()
            .iter()
            .flat_map(|r| r.iter().filter_map(|c| c.style))
            .collect();
        styles.sort_by_key(|s| format!("{s:?}"));
        styles.dedup();
        for want in [
            TimelineCellStyle::Title,
            TimelineCellStyle::Section,
            TimelineCellStyle::SectionFade(1),
            TimelineCellStyle::SectionFade(2),
            TimelineCellStyle::SectionFade(3),
            TimelineCellStyle::Spine,
            TimelineCellStyle::Period,
            TimelineCellStyle::PeriodFade(1),
            TimelineCellStyle::PeriodFade(2),
            TimelineCellStyle::PeriodFade(3),
            TimelineCellStyle::Event,
        ] {
            assert!(styles.contains(&want), "missing {want:?} in {styles:?}");
        }
        assert_eq!(
            render_timeline_grid_text(&grid),
            render_timeline_diagram(
                "timeline\n title Roadmap\n section Now\n 2026 : Ship",
                &opts()
            )
            .unwrap()
        );
    }
    #[test]
    fn section_joins_ramps() {
        let grid = draw_timeline_diagram_grid(
            &parse_mermaid_timeline_diagram(
                "timeline\n section Morning\n 09:00 : Start\n section Midday\n 12:00 : Continue",
            )
            .unwrap(),
            &opts(),
        )
        .unwrap();
        let text = render_timeline_grid_text(&grid);
        assert!(text.contains("Morning ───┐"), "{text}");
        assert!(text.contains("Midday ───┤"), "{text}");
        let row0: Vec<TimelineCellStyle> = grid.rows()[0].iter().filter_map(|c| c.style).collect();
        assert_eq!(
            row0,
            vec![
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::Section,
                TimelineCellStyle::SectionFade(1),
                TimelineCellStyle::SectionFade(2),
                TimelineCellStyle::SectionFade(3),
                TimelineCellStyle::Spine,
            ]
        );
    }
}

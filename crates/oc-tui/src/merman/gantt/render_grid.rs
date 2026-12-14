//! Port of upstream `gantt/render-grid.ts`.
use super::style::ResolvedGanttStyleColors;
use super::types::GanttCellStyle;
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::DiagramRgba;

pub type GanttGrid = DiagramCanvas<GanttCellStyle, ()>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GanttStyledRun {
    pub text: String,
    pub style: Option<GanttCellStyle>,
    pub fg: Option<DiagramRgba>,
}

pub fn render_gantt_grid_text(grid: &GanttGrid) -> String {
    grid.to_string_with(DiagramCanvasTextOptions {
        trim_top: false,
        trim_bottom: true,
    })
}
pub fn render_gantt_styled(
    grid: &GanttGrid,
    colors: &ResolvedGanttStyleColors,
) -> Vec<Vec<GanttStyledRun>> {
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |c| Some(format!("{:?}", c.style)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(GanttStyledRun {
                    fg: run.style.map(|s| colors.color_for(s)),
                    text: run.text,
                    style: run.style,
                })
        },
        &mut || lines.borrow_mut().push(Vec::new()),
        RunKeyMode::Keyed,
        DiagramCanvasTextOptions {
            trim_top: false,
            trim_bottom: true,
        },
    );
    lines.into_inner()
}

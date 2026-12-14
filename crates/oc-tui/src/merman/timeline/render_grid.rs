//! Port of upstream `timeline/render-grid.ts`.
use super::style::ResolvedTimelineStyleColors;
use super::types::TimelineCellStyle;
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::DiagramRgba;

pub type TimelineGrid = DiagramCanvas<TimelineCellStyle, ()>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineStyledRun {
    pub text: String,
    pub style: Option<TimelineCellStyle>,
    pub fg: Option<DiagramRgba>,
}

pub fn render_timeline_grid_text(grid: &TimelineGrid) -> String {
    grid.to_string_with(DiagramCanvasTextOptions {
        trim_top: false,
        trim_bottom: true,
    })
}
pub fn render_timeline_styled(
    grid: &TimelineGrid,
    colors: &ResolvedTimelineStyleColors,
) -> Vec<Vec<TimelineStyledRun>> {
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |c| Some(format!("{:?}", c.style)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(TimelineStyledRun {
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

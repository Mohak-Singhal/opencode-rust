//! Port of upstream `sequence/render-grid.ts`.
use super::style::ResolvedSequenceStyleColors;
use super::types::SequenceCellStyle;
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::DiagramRgba;

pub type SequenceGrid = DiagramCanvas<SequenceCellStyle, ()>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SequenceStyledRun {
    pub text: String,
    pub style: Option<SequenceCellStyle>,
    pub fg: Option<DiagramRgba>,
    pub bg: Option<DiagramRgba>,
}

pub fn render_sequence_grid_text(grid: &SequenceGrid) -> String {
    grid.to_string_default()
}
pub fn render_sequence_styled(
    grid: &SequenceGrid,
    colors: &ResolvedSequenceStyleColors,
) -> Vec<Vec<SequenceStyledRun>> {
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |c| Some(format!("{:?}", c.style)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(SequenceStyledRun {
                    fg: run.style.map(|s| colors.color_for(s)),
                    bg: run.style.and_then(|s| colors.background_for(s)),
                    text: run.text,
                    style: run.style,
                })
        },
        &mut || lines.borrow_mut().push(Vec::new()),
        RunKeyMode::Keyed,
        DiagramCanvasTextOptions::default(),
    );
    lines.into_inner()
}

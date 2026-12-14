//! Port of upstream `state/render-grid.ts`.
use super::style::ResolvedStateStyleColors;
use super::types::StateCellStyle;
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::DiagramRgba;

pub type StateGrid = DiagramCanvas<StateCellStyle, ()>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateStyledRun {
    pub text: String,
    pub style: Option<StateCellStyle>,
    pub fg: Option<DiagramRgba>,
    pub bg: Option<DiagramRgba>,
}

pub fn render_state_grid_text(grid: &StateGrid) -> String {
    grid.to_string_with(DiagramCanvasTextOptions {
        trim_top: true,
        trim_bottom: true,
    })
}
pub fn render_state_styled(
    grid: &StateGrid,
    colors: &ResolvedStateStyleColors,
    backgrounds: &[(StateCellStyle, DiagramRgba)],
) -> Vec<Vec<StateStyledRun>> {
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |c| Some(format!("{:?}", c.style)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(StateStyledRun {
                    fg: run.style.map(|s| colors.color_for(s)),
                    bg: run
                        .style
                        .and_then(|s| backgrounds.iter().find(|(x, _)| *x == s).map(|(_, c)| *c)),
                    text: run.text,
                    style: run.style,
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

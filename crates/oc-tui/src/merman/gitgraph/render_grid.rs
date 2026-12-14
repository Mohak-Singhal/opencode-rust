//! Port of upstream `gitgraph/render-grid.ts`.
use super::style::ResolvedGitGraphStyleColors;
use super::types::GitGraphCellStyle;
use crate::merman::core::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};
use crate::merman::core::color::DiagramRgba;

pub type GitGraphGrid = DiagramCanvas<GitGraphCellStyle, ()>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitGraphStyledRun {
    pub text: String,
    pub style: Option<GitGraphCellStyle>,
    pub fg: Option<DiagramRgba>,
}

pub fn render_gitgraph_grid_text(grid: &GitGraphGrid) -> String {
    grid.to_string_with(DiagramCanvasTextOptions {
        trim_top: false,
        trim_bottom: true,
    })
}
pub fn render_gitgraph_styled(
    grid: &GitGraphGrid,
    colors: &ResolvedGitGraphStyleColors,
) -> Vec<Vec<GitGraphStyledRun>> {
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |c| Some(format!("{:?}", c.style)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(GitGraphStyledRun {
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

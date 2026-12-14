//! Port of upstream `core/render-grid.ts` (owned run vectors).
use super::canvas::{DiagramCanvas, DiagramCanvasTextOptions, RunKeyMode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledRun<Style> {
    pub text: String,
    pub style: Option<Style>,
    pub attributes: Option<u8>,
}

pub fn render_grid_runs_keyed<Style, Metadata, K>(
    grid: &DiagramCanvas<Style, Metadata>,
    key_of: impl Fn(&super::canvas::DiagramCanvasCell<Style, Metadata>) -> K,
) -> Vec<Vec<StyledRun<Style>>>
where
    Style: Clone + PartialEq,
    Metadata: Clone + Default + PartialEq,
    K: PartialEq,
{
    let lines = std::cell::RefCell::new(vec![Vec::new()]);
    grid.for_each_run_keyed(
        |cell| Some(key_of(cell)),
        &mut |run| {
            lines
                .borrow_mut()
                .last_mut()
                .expect("lines always holds at least one line")
                .push(StyledRun {
                    text: run.text,
                    style: run.style,
                    attributes: None,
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

//! GitGraph grammar port (upstream `gitgraph/`).

pub mod drawing;
pub mod parser;
pub mod render_grid;
pub mod style;
pub mod types;

pub use drawing::draw_gitgraph_diagram_grid;
pub use parser::{is_mermaid_gitgraph_diagram, parse_mermaid_gitgraph_diagram};
pub use render_grid::{render_gitgraph_grid_text, render_gitgraph_styled};
pub use style::{GitGraphStyleColors, ResolvedGitGraphStyleColors, resolve_gitgraph_style_colors};
pub use types::*;

use crate::merman::core::canvas::DiagramCanvasSizeError;
use crate::merman::diagnostics::MermaidSyntaxError;

#[derive(Debug)]
pub enum GitGraphRenderError {
    Syntax(MermaidSyntaxError),
    Canvas(DiagramCanvasSizeError),
}
impl std::fmt::Display for GitGraphRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => write!(f, "{e}"),
            Self::Canvas(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for GitGraphRenderError {}

pub fn render_gitgraph_diagram(
    content: &str,
    options: &GitGraphDiagramRenderOptions,
) -> Result<String, GitGraphRenderError> {
    let diagram = parse_mermaid_gitgraph_diagram(content).map_err(GitGraphRenderError::Syntax)?;
    let grid =
        draw_gitgraph_diagram_grid(&diagram, options).map_err(GitGraphRenderError::Canvas)?;
    Ok(render_gitgraph_grid_text(&grid))
}
pub fn try_render_gitgraph_diagram(
    content: &str,
    options: &GitGraphDiagramRenderOptions,
) -> Option<String> {
    render_gitgraph_diagram(content, options).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opts() -> GitGraphDiagramRenderOptions {
        Default::default()
    }
    #[test]
    fn renders_branch_merge_golden() {
        let source = "gitGraph\n      commit id: \"baseline\"\n      branch refactor\n      commit id: \"extract-seam\" msg: \"Extract seam\"\n      commit id: \"add-tests\" tag: \"ready\"\n      checkout main\n      commit id: \"unrelated-fix\"\n      merge refactor id: \"land-refactor\" tag: \"v2\"";
        assert_eq!(
            render_gitgraph_diagram(source, &opts()).unwrap(),
            "●    baseline\n├─╮\n│ ●  Extract seam\n│ ●  add-tests  [refactor] [ready]\n● │  unrelated-fix\n◎─╯  land-refactor  [main] [v2]"
        );
    }
    #[test]
    fn wide_lane_golden() {
        let out = render_gitgraph_diagram("gitGraph\n        commit id: base\n        branch one\n        branch two\n        commit id: work", &opts()).unwrap();
        assert_eq!(out, "●      base  [main] [one]\n├───╮\n    ●  work  [two]");
    }
    #[test]
    fn direction_semantics() {
        let src = "gitGraph BT:\n commit id: one";
        let d = parse_mermaid_gitgraph_diagram(src).unwrap();
        assert_eq!(d.direction, GitGraphDirection::Bt);
        let mut o = opts();
        o.direction = Some(GitGraphDirection::Lr);
        assert_eq!(
            render_gitgraph_grid_text(&draw_gitgraph_diagram_grid(&d, &o).unwrap()),
            render_gitgraph_diagram(src, &opts()).unwrap()
        );
    }
    #[test]
    fn styles_and_keys() {
        let grid = draw_gitgraph_diagram_grid(&parse_mermaid_gitgraph_diagram("gitGraph\n        commit id: base\n        branch feature\n        commit id: work type: REVERSE\n        checkout main\n        commit id: checkpoint type: HIGHLIGHT\n        merge feature id: done").unwrap(), &opts()).unwrap();
        let mut styles: Vec<GitGraphCellStyle> = grid
            .rows()
            .iter()
            .flat_map(|r| r.iter().filter_map(|c| c.style))
            .collect();
        styles.sort_by_key(|s| format!("{s:?}"));
        styles.dedup();
        for want in [
            GitGraphCellStyle::Branch(0),
            GitGraphCellStyle::Branch(1),
            GitGraphCellStyle::Commit,
            GitGraphCellStyle::Reverse,
            GitGraphCellStyle::Highlight,
            GitGraphCellStyle::Merge,
            GitGraphCellStyle::Label,
        ] {
            assert!(styles.contains(&want), "missing {want:?} in {styles:?}");
        }
    }
    #[test]
    fn shorthand_render_contains_decoration() {
        let out = render_gitgraph_diagram("gitGraph\n      commit id: base\n      branch feature\n      checkout main\n      commit id: next", &opts()).unwrap();
        assert!(out.contains("base  [feature]"), "{out}");
    }
}

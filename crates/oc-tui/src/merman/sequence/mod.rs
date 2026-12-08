//! Sequence grammar port (upstream `sequence/`).

pub mod drawing;
pub mod options;
pub mod parser;
pub mod placement;
pub mod render_grid;
pub mod style;
pub mod types;

pub use drawing::draw_sequence_diagram_grid;
pub use parser::{is_mermaid_sequence_diagram, parse_mermaid_sequence_diagram};
pub use placement::create_sequence_placement_plan;
pub use render_grid::{render_sequence_grid_text, render_sequence_styled};
pub use style::{ResolvedSequenceStyleColors, SequenceStyleColors, resolve_sequence_style_colors};
pub use types::*;

use crate::merman::core::canvas::DiagramCanvasSizeError;
use crate::merman::diagnostics::MermaidSyntaxError;

#[derive(Debug)]
pub enum SequenceRenderError {
    Syntax(MermaidSyntaxError),
    Canvas(DiagramCanvasSizeError),
}
impl std::fmt::Display for SequenceRenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(e) => write!(f, "{e}"),
            Self::Canvas(e) => write!(f, "{e}"),
        }
    }
}
impl std::error::Error for SequenceRenderError {}

pub fn render_sequence_diagram(
    content: &str,
    options: &SequenceDiagramRenderOptions,
) -> Result<String, SequenceRenderError> {
    let diagram = parse_mermaid_sequence_diagram(content).map_err(SequenceRenderError::Syntax)?;
    let grid =
        draw_sequence_diagram_grid(&diagram, options).map_err(SequenceRenderError::Canvas)?;
    Ok(render_sequence_grid_text(&grid))
}
pub fn try_render_sequence_diagram(
    content: &str,
    options: &SequenceDiagramRenderOptions,
) -> Option<String> {
    render_sequence_diagram(content, options).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn normalize(expected: &str) -> String {
        let owned = expected.replace("\r\n", "\n");
        let mut lines: Vec<&str> = owned.split('\n').collect();
        while lines.first().is_some_and(|l| l.trim().is_empty()) {
            lines.remove(0);
        }
        while lines.last().is_some_and(|l| l.trim().is_empty()) {
            lines.pop();
        }
        let ind = lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.len() - l.trim_start_matches(|c: char| c.is_whitespace()).len())
            .min()
            .unwrap_or(0);
        lines
            .iter()
            .map(|line| {
                let mut end = 0;
                for (i, b) in line.bytes().enumerate() {
                    if i >= ind {
                        break;
                    }
                    if b == b' ' || b == b'\t' {
                        end = i + 1;
                    } else {
                        break;
                    }
                }
                &line[end..]
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn opts() -> SequenceDiagramRenderOptions {
        Default::default()
    }
    #[test]
    fn golden_basic() {
        let out = render_sequence_diagram("sequenceDiagram\n  participant B as Browser\n  participant S as Server\n  B->>S: GET /\n  S-->>B: 401 WWW-Auth", &opts()).unwrap();
        assert_eq!(
            out,
            normalize(
                "\n      Browser           Server\n      ───┬───           ───┬──\n         │                 │\n         │ GET /           │\n         ├─────────────────►\n         │                 │\n         │ 401 WWW-Auth    │\n         ◄─────────────────┤\n         │                 │\n    "
            )
        );
    }
    #[test]
    fn golden_compact() {
        let src = "sequenceDiagram\n  participant Leaf as leaf tool\n  participant Location as LocationMutation\n  participant File as FileMutation\n  Leaf->>Location: resolve(path)\n  Location-->>Leaf: Plan(target, authority anchor)\n  Leaf->>File: commit(plan)\n  File->>Location: revalidate(plan)\n  Location-->>File: same target or reject";
        let mut o = opts();
        o.compact = true;
        let out = render_sequence_diagram(src, &o).unwrap();
        assert_eq!(
            out,
            normalize(
                "\n      leaf tool                       LocationMutation             FileMutation\n          │                                   │                          │\n          ├───────── resolve(path) ───────────►                          │\n          │                                   │                          │\n          ◄─ Plan(target, authority anchor) ──┤                          │\n          │                                   │                          │\n          ├─────────────────────── commit(plan) ─────────────────────────►\n          │                                   │                          │\n          │                                   ◄─── revalidate(plan) ─────┤\n          │                                   │                          │\n          │                                   ├─ same target or reject ──►\n          │                                   │                          │\n    "
            )
        );
    }
    #[test]
    fn compact_structured_visible() {
        let src = "sequenceDiagram\n  participant Worker\n  participant Store\n  Note over Worker,Store: transaction\n  alt accepted\n    Worker->>Worker: prepare\n    Worker->>Store: commit\n  end";
        let mut o = opts();
        o.compact = true;
        let out = render_sequence_diagram(src, &o).unwrap();
        let mut pos = 0;
        for needle in [
            "Worker",
            "Store",
            "transaction",
            "alt: accepted",
            "prepare",
            "commit",
        ] {
            let found = out[pos..].find(needle).map(|i| pos + i);
            assert!(found.is_some(), "missing {needle} in:\n{out}");
            pos = found.unwrap();
        }
    }
    #[test]
    fn autonumber_and_heads() {
        let d = parse_mermaid_sequence_diagram(
            "sequenceDiagram\n  autonumber 10 5\n  A->B: one\n  A-xB: two\n  A-)B: three",
        )
        .unwrap();
        assert_eq!(d.messages[0].number, Some(10));
        assert_eq!(d.messages[1].number, Some(15));
        assert_eq!(d.messages[1].head, Some(SequenceArrowHead::Cross));
        assert_eq!(d.messages[2].head, Some(SequenceArrowHead::Async));
        assert_eq!(d.messages[0].head, Some(SequenceArrowHead::Open));
    }
    #[test]
    fn box_group_and_activation() {
        let d = parse_mermaid_sequence_diagram("sequenceDiagram\n  box navy API\n    participant A\n    participant B\n  end\n  A->>+B: start\n  B-->>-A: done").unwrap();
        assert_eq!(d.groups.len(), 1);
        assert_eq!(d.groups[0].label, "API");
        assert_eq!(
            d.groups[0].participant_ids,
            vec!["A".to_string(), "B".to_string()]
        );
        assert_eq!(d.messages[0].activate.as_deref(), Some("B"));
        assert_eq!(d.messages[1].deactivate.as_deref(), Some("B"));
    }
    #[test]
    fn errors() {
        assert!(parse_mermaid_sequence_diagram("sequenceDiagram\n  A<<->>B: x").is_err());
        assert!(parse_mermaid_sequence_diagram("sequenceDiagram\n  else oops").is_err());
        assert!(parse_mermaid_sequence_diagram("sequenceDiagram\n  end").is_err());
        assert!(parse_mermaid_sequence_diagram("sequenceDiagram\n  alt x\n    A->>B: y").is_err());
    }
}

//! State grammar port (upstream `state/`).

pub mod drawing;
pub mod endpoint;
pub mod layout;
pub mod note;
pub mod options;
pub mod parser;
pub mod render_grid;
pub mod routing;
pub mod search;
pub mod style;
pub mod types;
pub mod visible_model;

pub use drawing::{StateDrawing, create_state_diagram_drawing, draw_state_diagram_grid};
pub use endpoint::{
    normalize_state_diagram_endpoint, state_diagram_end_marker_id, state_diagram_marker_id,
    state_diagram_start_marker_id,
};
pub use layout::{
    BoxBounds, StateDiagramBoxBounds, StateDiagramLayout, StateDiagramLayoutOptions,
    StateDiagramNoteBounds, create_state_diagram_layout, separate_external_bounds_from_composites,
    translate_state_diagram_layout,
};
pub use options::normalize_state_min_state_gap;
pub use parser::{is_mermaid_state_diagram, parse_mermaid_state_diagram};
pub use render_grid::{render_state_grid_text, render_state_styled};
pub use routing::{
    create_state_transition_junction_plans, create_state_transition_render_plans,
    create_state_transition_route_plans, has_reverse_transition, is_state_horizontal_feedback,
    measure_state_transition_label,
};
pub use style::{ResolvedStateStyleColors, StateStyleColors, resolve_state_style_colors};
pub use types::*;
pub use visible_model::{
    StateVisibleDiagram, is_hidden_composite_marker, prepare_visible_state_diagram,
};

pub fn render_state_diagram(
    content: &str,
    options: &StateDiagramRenderOptions,
) -> Result<String, String> {
    let diagram = parse_mermaid_state_diagram(content).map_err(|e| e.to_string())?;
    let grid = draw_state_diagram_grid(&diagram, options)?;
    Ok(render_state_grid_text(&grid))
}
pub fn try_render_state_diagram(
    content: &str,
    options: &StateDiagramRenderOptions,
) -> Option<String> {
    render_state_diagram(content, options).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opts() -> StateDiagramRenderOptions {
        Default::default()
    }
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
    #[test]
    fn golden_horizontal() {
        let out = render_state_diagram("stateDiagram-v2\n  direction LR\n  [*] --> Idle\n  Idle --> Loading: submit\n  Loading --> Success: done\n  Success --> [*]", &opts()).unwrap();
        assert_eq!(
            out,
            normalize(
                "\n                    ╭──────╮   submit    ╭─────────╮    done     ╭─────────╮\n      ●────────────▶│ Idle ├────────────▶│ Loading ├────────────▶│ Success ├────────────▶◎\n                    ╰──────╯             ╰─────────╯             ╰─────────╯\n    "
            )
        );
    }
    #[test]
    fn golden_self_vertical() {
        let out = render_state_diagram(
            "stateDiagram-v2\n  direction TB\n  Working --> Working: retry",
            &opts(),
        )
        .unwrap();
        assert_eq!(
            out,
            normalize(
                "\n      ╭─────────╮\n      │ Working │\n      ╰──┬──────╯\n         │    ▲ retry\n         ╰────╯\n    "
            )
        );
    }
    #[test]
    fn choice_inline_snapshot() {
        let out = render_state_diagram("stateDiagram-v2\n  direction LR\n  state Decision <<choice>>\n  [*] --> Editing\n  Editing --> Editing: type\n  Editing --> Decision: submit\n  Decision --> Saved: ok\n  Decision --> Error: fail\n  Error --> Editing: retry", &opts()).unwrap();
        let expected = [
            "              ╭─────────╮   submit          ok      ╭───────╮",
            "●────────────▶│ Editing ├────────────▶◆────────────▶│ Saved │",
            "              ╰──┬──────╯             │             ╰───────╯",
            "               ▲ │    ▲ type          │ fail",
            "               │ ╰────╯               │",
            "               │                      ▼",
            "               │                  ╭───────╮",
            "               │                  │ Error │",
            "               │                  ╰───┬───╯",
            "               │                      │",
            "               │                      │",
            "               │        retry         │",
            "               ╰──────────────────────╯",
        ]
        .join("\n");
        assert_eq!(out, expected);
    }
    #[test]
    fn rl_reversed_and_bt() {
        let out =
            render_state_diagram("stateDiagram-v2\n  direction RL\n  A --> B", &opts()).unwrap();
        let row = out
            .split('\n')
            .find(|l| l.contains(" A ") && l.contains(" B "))
            .unwrap();
        assert!(row.find('B').unwrap() < row.find('A').unwrap(), "{out}");
        assert!(out.contains('◀'), "{out}");
        let src = "stateDiagram-v2\n  direction BT\n  A --> B";
        let drawing =
            create_state_diagram_drawing(&parse_mermaid_state_diagram(src).unwrap(), &opts())
                .unwrap();
        assert!(drawing.layout.bounds["A"].top > drawing.layout.bounds["B"].top);
        assert!(render_state_grid_text(&drawing.grid).contains('▲'));
    }
    #[test]
    fn standalone_choice_trims() {
        for dir in ["LR", "RL"] {
            let out = render_state_diagram(
                &format!("stateDiagram-v2\n  direction {dir}\n  state Decision <<choice>>"),
                &opts(),
            )
            .unwrap();
            assert_eq!(out, "◆");
        }
    }
    #[test]
    fn parallel_labels_survive() {
        for dir in ["LR", "TB"] {
            let out = render_state_diagram(
                &format!("stateDiagram-v2\n  direction {dir}\n  A --> B: first\n  A --> B: second"),
                &opts(),
            )
            .unwrap();
            assert!(
                out.contains("first") && out.contains("second"),
                "{dir}:\n{out}"
            );
        }
    }
    #[test]
    fn composite_note_parse_and_visible_collapse() {
        let parsed = parse_mermaid_state_diagram("stateDiagram-v2\n  [*] --> Authenticated: login\n  state Authenticated {\n    [*] --> Idle\n    Idle --> Editing: open\n    Editing --> [*]: save\n  }\n  Authenticated --> [*]: logout").unwrap();
        let visible = prepare_visible_state_diagram(&parsed);
        assert!(
            !visible
                .states
                .iter()
                .any(|s| s.id == "Authenticated.__start")
        );
        assert!(!visible.states.iter().any(|s| s.id == "Authenticated.__end"));
        let entry = visible
            .transitions
            .iter()
            .find(|t| t.from == "__start")
            .unwrap();
        assert_eq!((entry.to.as_str(), entry.label.as_str()), ("Idle", "login"));
        let exit = visible
            .transitions
            .iter()
            .find(|t| t.to == "__end")
            .unwrap();
        assert_eq!(
            (exit.from.as_str(), exit.label.as_str()),
            ("Editing", "save<br/>logout")
        );
    }
    #[test]
    fn nested_collapse() {
        let visible = prepare_visible_state_diagram(&parse_mermaid_state_diagram("stateDiagram-v2\n  state Session {\n    [*] --> Open\n    state Open {\n      [*] --> Clean\n      Clean --> Dirty: edit\n      Dirty --> Clean: save\n    }\n    Open --> [*]: close\n  }\n  [*] --> Session\n  Session --> [*]").unwrap());
        assert_eq!(
            visible
                .states
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            vec!["Clean", "Dirty", "__start", "__end"]
        );
        assert!(
            visible
                .transitions
                .iter()
                .any(|t| t.from == "__start" && t.to == "Clean" && t.label.is_empty())
        );
    }
    #[test]
    fn styles_separate_and_note_ramp() {
        let grid = draw_state_diagram_grid(
            &parse_mermaid_state_diagram("stateDiagram-v2\n  state Group {\n    A --> [*]\n  }")
                .unwrap(),
            &opts(),
        )
        .unwrap();
        let mut styles: Vec<StateCellStyle> = grid
            .rows()
            .iter()
            .flat_map(|r| r.iter().filter_map(|c| c.style))
            .collect();
        styles.sort_by_key(|s| format!("{s:?}"));
        styles.dedup();
        for want in [
            StateCellStyle::State,
            StateCellStyle::StateBorder,
            StateCellStyle::Composite,
            StateCellStyle::CompositeLabel,
        ] {
            assert!(styles.contains(&want), "missing {want:?}");
        }
        let colors = resolve_state_style_colors(&StateStyleColors {
            note_connector: Some(crate::merman::core::color::DiagramRgba::from_ints(
                0, 0, 0, 255,
            )),
            note_border: Some(crate::merman::core::color::DiagramRgba::from_ints(
                200, 200, 200, 255,
            )),
            ..Default::default()
        });
        let reds = [
            colors.note_connector.r,
            colors.note_connector_ramp[0].r,
            colors.note_connector_ramp[1].r,
            colors.note_connector_ramp[2].r,
            colors.note_border.r,
        ];
        let mut sorted = reds;
        sorted.sort();
        assert_eq!(reds, sorted);
        assert_eq!(
            reds.iter().collect::<std::collections::HashSet<_>>().len(),
            5
        );
    }
    #[test]
    fn cyclic_note_diagram_complete() {
        let src = "stateDiagram-v2\n  direction TD\n  state \"Node S13_0\" as S13_0\n  state \"Node S13_1\" as S13_1\n  state \"Node S13_2\" as S13_2\n  state \"Node S13_3\" as S13_3\n  state \"Node S13_4\" as S13_4\n  S13_0 --> S13_1: state_edge_13_0\n  S13_1 --> S13_2: state_edge_13_1\n  S13_2 --> S13_3: state_edge_13_2\n  S13_3 --> S13_4: state_edge_13_3\n  S13_0 --> S13_2: state_edge_13_4\n  S13_4 --> S13_1: state_edge_13_5\n  S13_2 --> S13_0: state_edge_13_6\n  S13_1 --> S13_2: state_edge_13_7\n  S13_3 --> S13_2: state_edge_13_8\n  S13_3 --> S13_0: state_edge_13_9\n  S13_0 --> S13_0: state_edge_13_10\n  note left of S13_0: state_note_13_0";
        let out = render_state_diagram(src, &opts()).unwrap();
        for i in 0..5 {
            assert!(
                out.contains(&format!("Node S13_{i}")),
                "missing node {i}:\n{out}"
            );
        }
        for i in 0..11 {
            assert!(
                out.contains(&format!("state_edge_13_{i}")),
                "missing edge {i}:\n{out}"
            );
        }
        assert!(out.contains("state_note_13_0"), "{out}");
    }
}

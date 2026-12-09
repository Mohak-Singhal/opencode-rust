//! Merman: terminal-grid rendering of Mermaid diagrams + latex math in markdown.
//! Unsupported/error diagrams fall back to raw fences (never a stub).

pub mod core;
pub mod detect;
pub mod diagnostics;
pub mod flowchart;
pub mod gantt;
pub mod gitgraph;
pub mod math;
pub mod sequence;
pub mod state;
pub mod timeline;

pub use detect::{detect_mermaid_diagram, is_mermaid_flowchart};
pub use diagnostics::{MermaidDiagramKind, MermaidSyntaxError};
pub use flowchart::drawing::draw_flowchart_diagram_grid;
pub use flowchart::layout::layout_flowchart_diagram;
pub use flowchart::options::FlowchartDiagramRenderOptions;
pub use flowchart::parser::{is_mermaid_flowchart_diagram, parse_mermaid_flowchart_diagram};
pub use flowchart::render::{
    MermanRenderError, render_flowchart_diagram, try_render_flowchart_diagram,
};
use flowchart::style::render_grid_styled_text;
pub use flowchart::style::{
    FlowchartCellStyle, FlowchartGrid, FlowchartStyleColors, ResolvedFlowchartStyleColors,
    StyledTextRun, resolve_flowchart_style_colors,
};

pub fn try_render_flowchart_styled(
    content: &str,
    options: &FlowchartDiagramRenderOptions,
    colors: &FlowchartStyleColors,
    backgrounds: &[(FlowchartCellStyle, crate::merman::core::color::DiagramRgba)],
) -> Option<Vec<Vec<StyledTextRun>>> {
    let diagram = parse_mermaid_flowchart_diagram(content).ok()?;
    let grid = draw_flowchart_diagram_grid(&diagram, options).ok()?;
    let resolved = resolve_flowchart_style_colors(colors);
    Some(render_grid_styled_text(&grid, &resolved, backgrounds))
}

pub fn try_render_flowchart_lines(
    content: &str,
    options: &FlowchartDiagramRenderOptions,
) -> Option<Vec<String>> {
    try_render_flowchart_diagram(content, options)
        .map(|t| t.split('\n').map(|l| l.to_string()).collect())
}

/// Generic styled-run shape shared by every grammar's styled output, so
/// markdown integrations convert all kinds through one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GenericStyledRun {
    pub text: String,
    pub fg: Option<crate::merman::core::color::DiagramRgba>,
    pub bg: Option<crate::merman::core::color::DiagramRgba>,
    pub attributes: Option<u8>,
}

/// Render any detected mermaid diagram to styled lines, `None` on
/// unsupported/error input (markdown keeps the raw fence).
pub fn try_render_mermaid_styled(
    content: &str,
    available_width: usize,
    palette: &DiagramPalette,
) -> Option<Vec<Vec<GenericStyledRun>>> {
    render_mermaid_styled_detailed(content, available_width, palette).ok()
}

/// Why a styled render failed: a syntax error, which upstream's streaming markdown renderer
/// recovers from with the last good diagram or a truncated prefix (`merman/src/markdown.ts`),
/// or anything else (unsupported diagram, draw failure), which keeps the raw fence.
#[derive(Debug)]
pub enum MermaidRenderFailure {
    Syntax(MermaidSyntaxError),
    Other,
}

/// [`try_render_mermaid_styled`] with the failure kept.
pub fn render_mermaid_styled_detailed(
    content: &str,
    available_width: usize,
    palette: &DiagramPalette,
) -> Result<Vec<Vec<GenericStyledRun>>, MermaidRenderFailure> {
    use MermaidRenderFailure::{Other, Syntax};
    let kind = detect_mermaid_diagram(content).ok_or(Other)?;
    let layout_max = 120usize.min(available_width.max(1)) as i32;
    let to_generic = |text: String,
                      fg: Option<crate::merman::core::color::DiagramRgba>,
                      bg: Option<crate::merman::core::color::DiagramRgba>,
                      attributes: Option<u8>| GenericStyledRun {
        text,
        fg,
        bg,
        attributes,
    };
    match kind {
        MermaidDiagramKind::Flowchart => {
            let colors = if palette.mono {
                let fg = palette.text;
                crate::merman::FlowchartStyleColors {
                    node: Some(fg),
                    node_border: Some(fg),
                    database: Some(fg),
                    database_border: Some(fg),
                    edge: Some(fg),
                    label: Some(fg),
                    group: Some(fg),
                    group_label: Some(fg),
                }
            } else {
                crate::merman::FlowchartStyleColors {
                    node: Some(palette.text),
                    node_border: Some(palette.muted),
                    database: Some(palette.text),
                    database_border: Some(palette.muted),
                    edge: Some(palette.muted),
                    label: Some(palette.text),
                    group: Some(palette.accent_soft),
                    group_label: Some(palette.accent_soft),
                }
            };
            let backgrounds = if palette.mono {
                vec![]
            } else {
                vec![(
                    crate::merman::FlowchartCellStyle::Label,
                    palette.label_background,
                )]
            };
            let options = crate::merman::FlowchartDiagramRenderOptions {
                compact: true,
                layout_max_width: Some(layout_max),
                ..Default::default()
            };
            let diagram = parse_mermaid_flowchart_diagram(content).map_err(Syntax)?;
            let grid = draw_flowchart_diagram_grid(&diagram, &options).map_err(|_| Other)?;
            let resolved = resolve_flowchart_style_colors(&colors);
            let lines = render_grid_styled_text(&grid, &resolved, &backgrounds);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, r.bg, r.attributes))
                        .collect()
                })
                .collect())
        }
        MermaidDiagramKind::Gantt => {
            let diagram =
                crate::merman::gantt::parse_mermaid_gantt_diagram(content).map_err(Syntax)?;
            let options = crate::merman::gantt::GanttDiagramRenderOptions {
                layout_max_width: Some(layout_max),
                ..Default::default()
            };
            let grid = crate::merman::gantt::draw_gantt_diagram_grid(&diagram, &options)
                .map_err(|_| Other)?;
            let colors = if palette.mono {
                mono_gantt(palette.text)
            } else {
                crate::merman::gantt::resolve_gantt_style_colors(
                    &crate::merman::gantt::GanttStyleColors {
                        title: Some(palette.text),
                        axis: Some(palette.muted),
                        background: Some(palette.background),
                        section: Some(palette.secondary),
                        task: Some(palette.primary),
                        active: Some(palette.primary),
                        critical: Some(palette.warning),
                        done: Some(palette.muted),
                        milestone: None,
                    },
                )
            };
            let lines = crate::merman::gantt::render_gantt_styled(&grid, &colors);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, None, None))
                        .collect()
                })
                .collect())
        }
        MermaidDiagramKind::GitGraph => {
            let diagram =
                crate::merman::gitgraph::parse_mermaid_gitgraph_diagram(content).map_err(Syntax)?;
            let grid =
                crate::merman::gitgraph::draw_gitgraph_diagram_grid(&diagram, &Default::default())
                    .map_err(|_| Other)?;
            let colors = if palette.mono {
                mono_gitgraph(palette.text)
            } else {
                crate::merman::gitgraph::resolve_gitgraph_style_colors(
                    &crate::merman::gitgraph::GitGraphStyleColors {
                        primary: Some(palette.primary),
                        secondary: Some(palette.secondary),
                        muted: Some(palette.muted),
                        warning: Some(palette.warning),
                        text: Some(palette.text),
                    },
                )
            };
            let lines = crate::merman::gitgraph::render_gitgraph_styled(&grid, &colors);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, None, None))
                        .collect()
                })
                .collect())
        }
        MermaidDiagramKind::Sequence => {
            let diagram =
                crate::merman::sequence::parse_mermaid_sequence_diagram(content).map_err(Syntax)?;
            let options = crate::merman::sequence::SequenceDiagramRenderOptions {
                compact: true,
                ..Default::default()
            };
            let grid = crate::merman::sequence::draw_sequence_diagram_grid(&diagram, &options)
                .map_err(|_| Other)?;
            let colors = if palette.mono {
                mono_sequence(palette.text)
            } else {
                crate::merman::sequence::resolve_sequence_style_colors(
                    &crate::merman::sequence::SequenceStyleColors {
                        participant: Some(palette.primary),
                        lifeline: Some(palette.muted),
                        group: Some(palette.secondary),
                        request: Some(palette.request),
                        response: Some(palette.response),
                        fragment: Some(palette.secondary),
                        fragment_label_bg: Some(palette.background),
                        note: Some(palette.note),
                        note_bg: Some(palette.note_background),
                    },
                )
            };
            let lines = crate::merman::sequence::render_sequence_styled(&grid, &colors);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, r.bg, None))
                        .collect()
                })
                .collect())
        }
        MermaidDiagramKind::State => {
            let diagram =
                crate::merman::state::parse_mermaid_state_diagram(content).map_err(Syntax)?;
            let options = crate::merman::state::StateDiagramRenderOptions {
                layout_max_width: Some(layout_max),
                ..Default::default()
            };
            let grid = crate::merman::state::draw_state_diagram_grid(&diagram, &options)
                .map_err(|_| Other)?;
            let colors = if palette.mono {
                mono_state(palette.text)
            } else {
                crate::merman::state::resolve_state_style_colors(
                    &crate::merman::state::StateStyleColors {
                        state: Some(palette.text),
                        state_border: Some(palette.muted),
                        composite: Some(palette.accent_soft),
                        composite_label: Some(palette.accent_soft),
                        transition: Some(palette.muted),
                        label: Some(palette.text),
                        note_border: Some(palette.warning),
                        note_text: Some(palette.warning),
                        note_connector: Some(palette.muted),
                        start: Some(palette.muted),
                        end: Some(palette.muted),
                        choice: Some(palette.secondary),
                    },
                )
            };
            let backgrounds = if palette.mono {
                vec![]
            } else {
                vec![(
                    crate::merman::state::StateCellStyle::Label,
                    palette.label_background,
                )]
            };
            let lines = crate::merman::state::render_state_styled(&grid, &colors, &backgrounds);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, r.bg, None))
                        .collect()
                })
                .collect())
        }
        MermaidDiagramKind::Timeline => {
            let diagram =
                crate::merman::timeline::parse_mermaid_timeline_diagram(content).map_err(Syntax)?;
            let grid =
                crate::merman::timeline::draw_timeline_diagram_grid(&diagram, &Default::default())
                    .map_err(|_| Other)?;
            let colors = if palette.mono {
                mono_timeline(palette.text)
            } else {
                crate::merman::timeline::resolve_timeline_style_colors(
                    &crate::merman::timeline::TimelineStyleColors {
                        title: Some(palette.text),
                        section: Some(palette.secondary),
                        period: Some(palette.warning),
                        spine: Some(palette.muted),
                        event: Some(palette.primary),
                    },
                )
            };
            let lines = crate::merman::timeline::render_timeline_styled(&grid, &colors);
            Ok(lines
                .into_iter()
                .map(|l| {
                    l.into_iter()
                        .map(|r| to_generic(r.text, r.fg, None, None))
                        .collect()
                })
                .collect())
        }
    }
}

/// Streaming last-good retention (`merman/src/markdown.ts`
/// `createMermaidCodeBlockRenderer`): the renderer keeps the last successful diagram per block,
/// so while a replacement fence streams in broken the previous diagram stays on screen, and a
/// fence whose error is only in its incomplete tail renders the lines before it. Callers key
/// blocks by `(hash of the text before the fence, code-block ordinal)` — stable across
/// append-only streaming updates of one document, like OpenTUI's per-block ids.
pub fn render_mermaid_styled_cached(
    key: (u64, usize),
    content: &str,
    available_width: usize,
    palette: &DiagramPalette,
) -> Option<Vec<Vec<GenericStyledRun>>> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static LAST_GOOD: RefCell<HashMap<(u64, usize), (MermaidDiagramKind, String)>> =
            RefCell::new(HashMap::new());
    }
    let claim = |kind: MermaidDiagramKind, source: &str| {
        LAST_GOOD.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() > 512 {
                cache.clear();
            }
            cache.insert(key, (kind, source.to_string()));
        });
    };
    match render_mermaid_styled_detailed(content, available_width, palette) {
        Ok(lines) => {
            if let Some(kind) = detect_mermaid_diagram(content) {
                claim(kind, content);
            }
            Some(lines)
        }
        Err(MermaidRenderFailure::Other) => None,
        Err(MermaidRenderFailure::Syntax(error)) => {
            // Reuse the last good diagram for this block when it is the same kind.
            let previous = LAST_GOOD.with(|cache| {
                cache
                    .borrow()
                    .get(&key)
                    .filter(|(kind, _)| *kind == error.kind)
                    .map(|(_, source)| source.clone())
            });
            if let Some(source) = previous {
                return render_mermaid_styled_detailed(&source, available_width, palette).ok();
            }
            // Incomplete tail: render the lines before the error when nothing follows it
            // (upstream: error past line 2 with only blank lines after it).
            let lines: Vec<&str> = content.lines().collect();
            if error.line_number > 2
                && error.line_number <= lines.len()
                && !lines[error.line_number..]
                    .iter()
                    .any(|line| !line.trim().is_empty())
            {
                let prefix = lines[..error.line_number - 1].join("\n");
                if let Ok(lines) = render_mermaid_styled_detailed(&prefix, available_width, palette)
                    && lines
                        .iter()
                        .any(|line| line.iter().any(|run| !run.text.trim().is_empty()))
                {
                    claim(error.kind, &prefix);
                    return Some(lines);
                }
            }
            None
        }
    }
}

/// Palette colors for diagram rendering (upstream `palette.ts` mapping).
#[derive(Clone, Copy, Debug)]
pub struct DiagramPalette {
    pub text: crate::merman::core::color::DiagramRgba,
    pub primary: crate::merman::core::color::DiagramRgba,
    pub secondary: crate::merman::core::color::DiagramRgba,
    pub muted: crate::merman::core::color::DiagramRgba,
    pub warning: crate::merman::core::color::DiagramRgba,
    pub request: crate::merman::core::color::DiagramRgba,
    pub response: crate::merman::core::color::DiagramRgba,
    pub note: crate::merman::core::color::DiagramRgba,
    pub note_background: crate::merman::core::color::DiagramRgba,
    pub background: crate::merman::core::color::DiagramRgba,
    pub accent_soft: crate::merman::core::color::DiagramRgba,
    pub label_background: crate::merman::core::color::DiagramRgba,
    pub mono: bool,
}

fn mono_gantt(
    fg: crate::merman::core::color::DiagramRgba,
) -> crate::merman::gantt::ResolvedGanttStyleColors {
    crate::merman::gantt::resolve_gantt_style_colors(&crate::merman::gantt::GanttStyleColors {
        title: Some(fg),
        axis: Some(fg),
        section: Some(fg),
        task: Some(fg),
        active: Some(fg),
        critical: Some(fg),
        done: Some(fg),
        milestone: Some(fg),
        background: None,
    })
}
fn mono_gitgraph(
    fg: crate::merman::core::color::DiagramRgba,
) -> crate::merman::gitgraph::ResolvedGitGraphStyleColors {
    crate::merman::gitgraph::resolve_gitgraph_style_colors(
        &crate::merman::gitgraph::GitGraphStyleColors {
            primary: Some(fg),
            secondary: Some(fg),
            muted: Some(fg),
            warning: Some(fg),
            text: Some(fg),
        },
    )
}
fn mono_sequence(
    fg: crate::merman::core::color::DiagramRgba,
) -> crate::merman::sequence::ResolvedSequenceStyleColors {
    crate::merman::sequence::resolve_sequence_style_colors(
        &crate::merman::sequence::SequenceStyleColors {
            participant: Some(fg),
            lifeline: Some(fg),
            group: Some(fg),
            request: Some(fg),
            response: Some(fg),
            fragment: Some(fg),
            fragment_label_bg: None,
            note: Some(fg),
            note_bg: None,
        },
    )
}
fn mono_state(
    fg: crate::merman::core::color::DiagramRgba,
) -> crate::merman::state::ResolvedStateStyleColors {
    crate::merman::state::resolve_state_style_colors(&crate::merman::state::StateStyleColors {
        state: Some(fg),
        state_border: Some(fg),
        composite: Some(fg),
        composite_label: Some(fg),
        transition: Some(fg),
        label: Some(fg),
        note_border: Some(fg),
        note_text: Some(fg),
        note_connector: Some(fg),
        start: Some(fg),
        end: Some(fg),
        choice: Some(fg),
    })
}
fn mono_timeline(
    fg: crate::merman::core::color::DiagramRgba,
) -> crate::merman::timeline::ResolvedTimelineStyleColors {
    crate::merman::timeline::resolve_timeline_style_colors(
        &crate::merman::timeline::TimelineStyleColors {
            title: Some(fg),
            section: Some(fg),
            period: Some(fg),
            spine: Some(fg),
            event: Some(fg),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn compact() -> FlowchartDiagramRenderOptions {
        FlowchartDiagramRenderOptions {
            compact: true,
            ..Default::default()
        }
    }
    fn render(c: &str, o: &FlowchartDiagramRenderOptions) -> String {
        render_flowchart_diagram(c, o).unwrap()
    }
    fn normalize(expected: &str) -> String {
        // Mirror upstream test/diagram.ts normalizeDiagram.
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
    fn golden_compact_horizontal() {
        let out = render(
            "flowchart LR\n  A[Idea] --> B[Parse]\n  B --> C[Render]\n  C --> D[Terminal]",
            &compact(),
        );
        assert_eq!(
            out,
            normalize(
                "\n      ╭──────╮    ╭───────╮    ╭────────╮    ╭──────────╮\n      │ Idea ├───▶│ Parse ├───▶│ Render ├───▶│ Terminal │\n      ╰──────╯    ╰───────╯    ╰────────╯    ╰──────────╯\n    "
            )
        );
    }
    #[test]
    fn golden_compact_vertical() {
        let out = render("flowchart TD\n  A[Start] --> B[Done]", &compact());
        assert_eq!(
            out,
            normalize(
                "\n      ╭───────╮\n      │ Start │\n      ╰───┬───╯\n          │\n          ▼\n      ╭──────╮\n      │ Done │\n      ╰──────╯\n    "
            )
        );
    }
    #[test]
    fn golden_chained_database() {
        let out = render(
            "flowchart LR\n  API --> Worker --> DB[(Database)]",
            &compact(),
        );
        assert_eq!(
            out,
            normalize(
                "\n                               ╭──────────╮\n      ╭─────╮    ╭────────╮    ├──────────┤\n      │ API ├───▶│ Worker ├───▶│ Database │\n      ╰─────╯    ╰────────╯    ├──────────┤\n                               ╰──────────╯\n    "
            )
        );
    }
    #[test]
    fn golden_graph_header() {
        let out = render(
            "graph LR\n  Client([Client]) --> API[API]\n  API --> Cache[(Cache)]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert_eq!(
            out,
            normalize(
                "\n                                     ╭───────╮\n      ╭────────╮       ╭─────╮       ├───────┤\n      │ Client ├──────▶│ API ├──────▶│ Cache │\n      ╰────────╯       ╰─────╯       ├───────┤\n                                     ╰───────╯\n    "
            )
        );
    }
    #[test]
    fn subroutine_thick_dashed() {
        let out = render(
            "flowchart LR\n  Parse[[Parse]] --> Layout[Layout]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("╭─┬─────┬─╮"), "{out}");
        assert!(out.contains("│ │Parse│ ├"), "{out}");
        let out = render(
            "flowchart LR\n  Build[Build] ==> Ship[Ship]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("━━━━━━▶"), "{out}");
        let out = render(
            "flowchart LR\n  Build[Build] -.-> Ship[Ship]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("──────▶"), "{out}");
    }
    #[test]
    fn decision_and_padded_labels() {
        let out = render(
            "flowchart LR\n  Build[Build] --> Gate{Ready?}\n  Gate -->|yes| Ship([Ship])\n  Gate -->|no| Fix[Fix]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("Ready?"), "{out}");
        assert!(out.contains("╭─╯"), "{out}");
        assert!(out.contains("╰─╮"), "{out}");
        assert!(out.contains("yes") && out.contains("no"), "{out}");
        assert!(!out.contains(['╱', '╲', '\\']), "{out}");
        let out = render(
            "flowchart LR\n  Gate{Ready?} -->|pass| Stage[(Stage)]\n  Gate -->|notes| Notes([Notes])",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains(" pass "), "{out}");
        assert!(out.contains(" notes "), "{out}");
    }
    #[test]
    fn shared_source_junction() {
        let src = "flowchart TB\n  A --> B\n  A --> C";
        let d = parse_mermaid_flowchart_diagram(src).unwrap();
        let layout = layout_flowchart_diagram(&d, &compact()).unwrap();
        let grid = draw_flowchart_diagram_grid(&d, &compact()).unwrap();
        let sp = layout.routes[0].points[0];
        assert_eq!(layout.routes[1].points[0], sp);
        assert_eq!(grid.get_cell(sp.x, sp.y).unwrap().char, "┴");
    }
    #[test]
    fn subgraph_styles() {
        let grid = draw_flowchart_diagram_grid(
            &parse_mermaid_flowchart_diagram("flowchart LR\n  subgraph Group\n    A[Node]\n  end")
                .unwrap(),
            &FlowchartDiagramRenderOptions::default(),
        )
        .unwrap();
        let styles: Vec<Option<FlowchartCellStyle>> = grid
            .rows()
            .iter()
            .flat_map(|r| r.iter().map(|c| c.style))
            .collect();
        assert!(styles.contains(&Some(FlowchartCellStyle::Group)));
        assert!(styles.contains(&Some(FlowchartCellStyle::GroupLabel)));
    }
    #[test]
    fn detection_fallback() {
        assert_eq!(
            detect_mermaid_diagram("flowchart LR\n  A --> B"),
            Some(MermaidDiagramKind::Flowchart)
        );
        assert_eq!(
            detect_mermaid_diagram("sequenceDiagram\n  A->>B: hi"),
            Some(MermaidDiagramKind::Sequence)
        );
        assert_eq!(
            detect_mermaid_diagram("gantt\n task :0, 1"),
            Some(MermaidDiagramKind::Gantt)
        );
        assert_eq!(
            detect_mermaid_diagram("gitGraph\n commit"),
            Some(MermaidDiagramKind::GitGraph)
        );
        assert_eq!(
            detect_mermaid_diagram("stateDiagram-v2\n A --> B"),
            Some(MermaidDiagramKind::State)
        );
        assert_eq!(
            detect_mermaid_diagram("timeline\n 2024 : Ship"),
            Some(MermaidDiagramKind::Timeline)
        );
        assert_eq!(detect_mermaid_diagram("pie title Pets"), None);
        assert_eq!(
            try_render_flowchart_diagram("flowchart LR\n  A((circle)) --> B", &compact()),
            None
        );
        assert_eq!(
            try_render_flowchart_diagram("flowchart LR\n  subgraph G\n    A\n", &compact()),
            None
        );
    }
    #[test]
    fn br_edge_labels() {
        let out = render(
            "flowchart LR\n  A[Start] -->|first<br/>second line| B[Finish]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(
            out.find("first").unwrap() < out.find("second line").unwrap(),
            "{out}"
        );
        assert!(!out.contains("<br"), "{out}");
    }
    #[test]
    fn bold_italic_attrs() {
        let lines=try_render_flowchart_styled("flowchart TD\n  A[\"<b>Service A</b>\"] --> B[\"<strong>Service B</strong><br/>Line 2\"]",&FlowchartDiagramRenderOptions::default(),&FlowchartStyleColors::default(),&[]).unwrap();
        let text: String = lines
            .iter()
            .flat_map(|l| l.iter().map(|r| r.text.clone()))
            .collect();
        assert!(
            text.contains("Service A") && text.contains("Service B"),
            "{text}"
        );
        assert!(
            !text.contains("<b>") && !text.contains("<strong>"),
            "{text}"
        );
        assert!(
            lines
                .iter()
                .flatten()
                .any(|r| r.text.contains("Service A") && r.attributes.is_some_and(|a| a & 1 != 0))
        );
    }
    #[test]
    fn labeled_vertical_branches_and_back_label() {
        let out = render(
            "flowchart TD\n  Input([Input]) --> Router[Route]\n  Router -->|hit| Cache[(Cache)]\n  Router -->|miss| Worker[Worker]",
            &FlowchartDiagramRenderOptions::default(),
        );
        for s in ["Input", "Route", "Cache", "Worker", "hit", "miss", "▼"] {
            assert!(out.contains(s), "{out}");
        }
        let out = render(
            "flowchart TD\n  A --> B\n  B -->|again| A",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("again"), "{out}");
    }
    #[test]
    fn unicode_labels_inside_frame() {
        let out = render(
            "flowchart LR\n  A[地域 gateway Ω] --> B[Cache café 🚀]",
            &FlowchartDiagramRenderOptions::default(),
        );
        assert!(out.contains("地域 gateway Ω"), "{out}");
        assert!(out.contains("Cache café 🚀"), "{out}");
        // No line may exceed the widest node frame + routes sanity bound (just ensure no panic / no replacement char strip)
        assert!(!out.contains('\u{fffd}'), "{out}");
    }
}

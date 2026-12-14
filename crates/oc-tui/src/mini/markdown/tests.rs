//! Unit tests.

use super::*;
use crate::mini::cell::Color;
use crate::mini::theme::MiniSyntax;

fn buffer_text(content: &str, width: usize) -> String {
    let syntax = MiniSyntax::default();
    let st = MdStyle {
        syntax: &syntax,
        fg: Color::WHITE,
        mono: false,
    };
    let (_, rendered) = render(content, None, false, width, &st);
    let buf = rendered.compose(width as u16);
    (0..buf.height)
        .map(|y| buf.row_text(y))
        .collect::<Vec<_>>()
        .join("\n")
}
#[test]
fn mermaid_flowchart_fence_renders_diagram() {
    let text = buffer_text("```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```", 60);
    assert!(text.contains("Start"), "{text}");
    assert!(text.contains("Done"), "{text}");
    assert!(text.contains('╭'), "{text}");
    assert!(!text.contains("flowchart LR"), "{text}");
}
#[test]
fn streaming_mermaid_keeps_the_last_good_diagram() {
    let good = buffer_text(
        "Before.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```",
        60,
    );
    assert!(good.contains("Start"), "{good}");
    let broken = buffer_text(
        "Before.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n@@@\n",
        60,
    );
    assert_eq!(broken, good, "the last good diagram is retained verbatim");
}
#[test]
fn resize_relayouts_the_same_parsed_state() {
    // The retained incremental parse state re-renders at each new width: prose rewraps
    // and the diagram re-prepares narrow, instead of keeping the wide layout.
    let syntax = MiniSyntax::default();
    let st = MdStyle {
        syntax: &syntax,
        fg: Color::WHITE,
        mono: false,
    };
    let content = "Some prose that keeps going and going so wrapping is visible at narrow widths.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```";
    let (state, _) = render(content, None, false, 100, &st);
    let text_at = |width: usize| {
        let buf = render_state(&state, width, &st).compose(width as u16);
        (0..buf.height)
            .map(|y| buf.row_text(y))
            .collect::<Vec<_>>()
            .join("\n")
    };
    for width in [100usize, 36, 100] {
        let text = text_at(width);
        assert!(
            text.lines().all(|l| l.trim_end().chars().count() <= width),
            "width {width}: {text}"
        );
        assert!(
            text.contains("Start") && text.contains("Done"),
            "width {width}: {text}"
        );
        assert!(!text.contains("```"), "width {width}: {text}");
    }
    assert!(text_at(36).lines().count() > text_at(100).lines().count());
}
#[test]
fn unsupported_mermaid_fence_falls_back_to_raw() {
    let text = buffer_text("```mermaid\npie title Pets\n  \"Cats\" : 4\n```", 60);
    assert!(text.contains("pie title Pets"), "{text}");
}

#[test]
fn mermaid_other_grammars_render_diagrams() {
    let text = buffer_text(
        "```mermaid\nsequenceDiagram\n  participant A\n  participant B\n  A->>B: hello\n```",
        60,
    );
    assert!(text.contains("hello") && text.contains('│'), "{text}");
    assert!(!text.contains("sequenceDiagram"), "{text}");
    let text = buffer_text("```mermaid\ntimeline\n  2024 : Ship\n```", 60);
    assert!(text.contains("Ship"), "{text}");
    let text = buffer_text("```math\n\\frac{x+1}{y-1}\n```", 60);
    assert!(text.contains("───────"), "{text}");
    assert!(!text.contains("\\frac"), "{text}");
}

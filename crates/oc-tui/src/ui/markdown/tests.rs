//! Tests for markdown rendering: links, session IDs, diagrams, math and relayout.

use super::*;
use crate::theme::{Mode, OPENCODE_V2, resolve};
use crate::ui::text::Click;
use ratatui::style::Modifier;

#[test]
fn finds_bare_urls_like_detect_links() {
    let t = "see https://bare.url/path. and (https://x.y/a_(b)) or HTTP://Q.r/s?x=1, `https://no` <https://z>";
    let found: Vec<&str> = bare_urls(t).into_iter().map(|(a, b)| &t[a..b]).collect();
    assert_eq!(
        found,
        [
            "https://bare.url/path",
            "https://x.y/a_(b)",
            "HTTP://Q.r/s?x=1",
            "https://no",
            "https://z"
        ]
    );
}

fn lines(text: &str, conceal: bool) -> Vec<String> {
    let doc: serde_json::Value = serde_json::from_str(OPENCODE_V2).unwrap();
    let t = resolve::resolve_document(&doc, Mode::Dark).unwrap();
    let st = SyntaxStyle::from_theme(&t);
    let o = MdOpts {
        theme: &t,
        syntax: &st,
        conceal,
        fg: t.markdown.text,
        mono: false,
        links: None,
    };
    render(text, 40, &o).into_iter().map(|l| l.text()).collect()
}

const KNOWN: &str = "ses_knownknownknownknownknownk";
const OTHER: &str = "ses_otherotherotherotherothero";

type Linked = (
    Vec<String>,
    Vec<(String, Click)>,
    Vec<(String, Option<String>)>,
);

/// Renders with links for `KNOWN` (titled) only: (rows, linked texts with their targets, mentioned IDs).
fn linked(text: &str, conceal: bool, width: usize) -> Linked {
    let doc: serde_json::Value = serde_json::from_str(OPENCODE_V2).unwrap();
    let t = resolve::resolve_document(&doc, Mode::Dark).unwrap();
    let st = SyntaxStyle::from_theme(&t);
    let label =
        |id: &str| (id == KNOWN).then(|| "Fix the flaky reconnect test on Windows".to_string());
    let links = SessionLinks::new(&label);
    let o = MdOpts {
        theme: &t,
        syntax: &st,
        conceal,
        fg: t.markdown.text,
        mono: false,
        links: Some(&links),
    };
    let out = render(text, width, &o);
    let found = out
        .iter()
        .flat_map(|l| l.segs.iter())
        .filter_map(|s| s.link.as_ref().map(|c| (s.text.clone(), (**c).clone())))
        .collect();
    for s in out
        .iter()
        .flat_map(|l| l.segs.iter())
        .filter(|s| s.link.is_some())
    {
        assert!(s.style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(s.style.fg, Some(t.markdown.link.tui()));
    }
    (out.iter().map(|l| l.text()).collect(), found, links.take())
}

/// `session-link.test.tsx` "session links in … markdown": only loaded sessions link; a long
/// title wraps and both rows open it; fenced code stays plain.
#[test]
fn session_ids_link_in_prose() {
    let text = format!("**中文** see {KNOWN} now\n\n- other {OTHER}\n\n```\n{KNOWN}\n```");
    let (rows, found, used) = linked(&text, true, 30);
    let link = Click::SessionLink(KNOWN.into());
    assert_eq!(
        found,
        vec![
            ("@Fix the flaky".to_string(), link.clone()),
            ("reconnect test on Windows".to_string(), link)
        ]
    );
    assert_eq!(rows[0], "中文 see @Fix the flaky");
    assert_eq!(rows[1], "reconnect test on Windows now");
    assert!(
        rows.iter().any(|r| r.starts_with("- other ses_other")),
        "{rows:?}"
    );
    assert_eq!(rows.last().unwrap(), KNOWN);
    assert_eq!(
        used,
        vec![
            (
                KNOWN.to_string(),
                Some("Fix the flaky reconnect test on Windows".to_string())
            ),
            (OTHER.to_string(), None)
        ]
    );
    // Source mode keeps the ID text, still a link; `@session:` mentions link too.
    let (rows, found, _) = linked(&format!("see @session:{KNOWN} now"), false, 80);
    assert_eq!(rows, [format!("see @session:{KNOWN} now")]);
    assert_eq!(
        found,
        vec![(
            format!("@session:{KNOWN}"),
            Click::SessionLink(KNOWN.into())
        )]
    );
}

/// "code spans link only when they are exactly an ID".
#[test]
fn code_spans_link_only_when_exactly_an_id() {
    let text = format!("Run `opencode --session {KNOWN}` or open `{KNOWN}`.");
    let (rows, found, _) = linked(&text, true, 200);
    assert_eq!(
        found.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        ["@Fix the flaky reconnect test on Windows"]
    );
    assert!(rows[0].contains(&format!("opencode --session {KNOWN}")));
    let (rows, found, _) = linked(&text, false, 200);
    assert_eq!(
        found.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        [KNOWN]
    );
    assert!(rows[0].contains(&format!("`opencode --session {KNOWN}`")));
}

#[test]
fn urls_and_markdown_links_keep_their_ids() {
    let text = format!("https://host/{KNOWN} and [x](https://h/{KNOWN}) and [{KNOWN}](https://h)");
    let (_, found, used) = linked(&text, true, 200);
    assert!(found.is_empty() && used.is_empty(), "{found:?}");
}

#[test]
fn basics() {
    assert_eq!(
        lines("# Title\n\nSome **bold** text", true),
        vec!["Title", "", "Some bold text"]
    );
    assert_eq!(lines("Some **bold**", false), vec!["Some **bold**"]);
    assert_eq!(lines("- a\n- b", true), vec!["- a", "- b"]);
    assert_eq!(lines("1. a\n2. b", true), vec!["1. a", "2. b"]);
    assert_eq!(lines("```rust\nfn x() {}\n```", true), vec!["fn x() {}"]);
    let t = lines("| a | b |\n|---|---|\n| 1 | 2 |", true);
    assert_eq!(t[0], "┌───┬───┐");
    assert_eq!(t[1], "│ a │ b │");
    assert_eq!(t.len(), 5);
}

#[test]
fn mermaid_flowchart_fence_renders_diagram() {
    let t = lines(
        "```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```",
        true,
    );
    let joined = t.join("\n");
    assert!(joined.contains("Start"), "{joined}");
    assert!(joined.contains("Done"), "{joined}");
    assert!(joined.contains('╭'), "{joined}");
    assert!(!joined.contains("```"), "{joined}");
    assert!(!joined.contains("flowchart LR"), "{joined}");
}

#[test]
fn streaming_mermaid_keeps_the_last_good_diagram() {
    // Upstream `lastGood` (`merman/src/markdown.ts`): while a replacement fence streams in
    // broken, the previous diagram stays instead of flickering to the raw fence.
    let good = lines(
        "Before.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```",
        true,
    );
    assert!(good.join("\n").contains("Start"), "{good:?}");
    let broken = lines(
        "Before.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n@@@\n",
        true,
    );
    assert_eq!(broken, good, "the last good diagram is retained verbatim");
}

#[test]
fn streaming_mermaid_renders_the_prefix_before_a_tail_error() {
    // No last-good yet: an error only in the incomplete tail renders the lines before it.
    let t = lines(
        "Other intro.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n@@@\n```",
        true,
    );
    let joined = t.join("\n");
    assert!(
        joined.contains("Start") && joined.contains("Done"),
        "{joined}"
    );
    assert!(!joined.contains("@@@"), "{joined}");
}

#[test]
fn mermaid_error_with_content_after_it_falls_back_to_raw() {
    let t = lines(
        "Third intro.\n\n```mermaid\nflowchart LR\n  @@@\n  A[Start] --> B[Done]\n```",
        true,
    );
    let joined = t.join("\n");
    assert!(
        joined.contains("flowchart LR") && joined.contains("@@@"),
        "{joined}"
    );
}

#[test]
fn resize_relayouts_prose_and_diagrams_to_the_new_width() {
    // Upstream re-renders every block at the new terminal width (OpenTUI blocks
    // re-measure; the merman renderer re-prepares at the new layout width). The port
    // renders from source text each frame, so every width must be honored exactly —
    // including shrinking back after growing (no stale wide layout retained).
    let doc = "Some prose that keeps going and going so wrapping is visible at narrow widths.\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```";
    let rendered = |width: usize| {
        let doc_json: serde_json::Value = serde_json::from_str(OPENCODE_V2).unwrap();
        let t = resolve::resolve_document(&doc_json, Mode::Dark).unwrap();
        let st = SyntaxStyle::from_theme(&t);
        let o = MdOpts {
            theme: &t,
            syntax: &st,
            conceal: true,
            fg: t.markdown.text,
            mono: false,
            links: None,
        };
        render(doc, width, &o)
    };
    for width in [100usize, 36, 100] {
        let rows = rendered(width);
        assert!(
            rows.iter().all(|l| l.width() <= width),
            "width {width}: {:?}",
            rows.iter().map(|l| l.text()).collect::<Vec<_>>()
        );
        let joined = rows.iter().map(|l| l.text()).collect::<Vec<_>>().join("\n");
        assert!(
            joined.contains("Start") && joined.contains("Done"),
            "width {width}: {joined}"
        );
        assert!(!joined.contains("```"), "width {width}: {joined}");
    }
    assert!(
        rendered(36).len() > rendered(100).len(),
        "narrow width wraps prose onto more lines"
    );
}

#[test]
fn unsupported_mermaid_fence_falls_back_to_raw() {
    let t = lines("```mermaid\nflowchart LR\n  A((Orbit)) --> B\n```", true);
    assert!(t.iter().any(|l| l.contains("flowchart LR")), "{t:?}");
    let t = lines("```mermaid\npie title Pets\n  \"Cats\" : 4\n```", true);
    assert!(t.iter().any(|l| l.contains("pie title Pets")), "{t:?}");
}

#[test]
fn mermaid_other_grammars_render_diagrams() {
    let t = lines(
        "```mermaid\nsequenceDiagram\n  participant A\n  participant B\n  A->>B: hello\n```",
        true,
    );
    let joined = t.join("\n");
    assert!(joined.contains("hello") && joined.contains('│'), "{joined}");
    assert!(!joined.contains("sequenceDiagram"), "{joined}");
    let t = lines(
        "```mermaid\ngantt\n  dateFormat YYYY-MM-DD\n  Plan :2026-08-01, 2d\n```",
        true,
    );
    assert!(t.join("\n").contains("Plan"), "{t:?}");
    let t = lines(
        "```mermaid\ngitGraph\n  commit id: base\n  branch feature\n  commit id: work\n```",
        true,
    );
    assert!(t.join("\n").contains("work"), "{t:?}");
    let t = lines("```mermaid\nstateDiagram-v2\n  A --> B: go\n```", true);
    assert!(t.join("\n").contains('╭'), "{t:?}");
    let t = lines("```mermaid\ntimeline\n  2024 : Ship\n```", true);
    assert!(t.join("\n").contains("Ship"), "{t:?}");
}

#[test]
fn math_fence_renders_formula_and_bad_math_falls_back() {
    let t = lines("```math\n\\frac{x+1}{y-1}\n```", true);
    let joined = t.join("\n");
    assert!(joined.contains("───────"), "{joined}");
    assert!(!joined.contains("\\frac"), "{joined}");
    let t = lines("```latex\n\\badunknown{x}\n```", true);
    assert!(t.iter().any(|l| l.contains("badunknown")), "{t:?}");
}

#[test]
fn inline_math_concealed_renders_one_row() {
    let t = lines("Energy is $E=mc^2$ end", true);
    assert_eq!(t, vec!["Energy is E = mc² end"], "{t:?}");
    // Dollars that are not math (space after opener) stay as typed.
    let t = lines("cost $5 or $10 today", true);
    assert_eq!(t, vec!["cost $5 or $10 today"], "{t:?}");
    // Source-level \(…\) segmentation (pulldown consumes the backslash in prose).
    let segs = split_math_segments(r"a \(\frac{x}{y}\) b $E=mc^2$ c");
    assert!(
        segs.iter()
            .any(|(_, tex)| tex.as_deref() == Some(r"\frac{x}{y}")),
        "{segs:?}"
    );
    // Unconcealed keeps source.
    let t2 = lines("Energy is $E=mc^2$", false);
    assert!(t2[0].contains("E=mc^2"), "{t2:?}");
}

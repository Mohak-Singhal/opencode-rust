use super::*;

#[test]
fn conceals_inline_markers() {
    let syntax = super::super::theme::fallback(crate::theme::Mode::Dark);
    let st = MiniSyntax::generate(
        &crate::theme::resolve::resolve_document(
            &serde_json::from_str(crate::theme::OPENCODE_V2).unwrap(),
            crate::theme::Mode::Dark,
        )
        .unwrap(),
        &|c| super::super::theme::nearest_indexed(&super::super::theme::ansi_palette(), c),
    );
    let _ = syntax;
    let text = "Hello **world** and `code` and *em*.";
    let chunks = to_chunks(
        text,
        &markdown_highlights(text),
        &st,
        true,
        None,
        Color::WHITE,
    );
    let plain: String = chunks.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(plain, "Hello world and code and em.");
    let heading = "# Title";
    let chunks = to_chunks(
        heading,
        &markdown_highlights(heading),
        &st,
        true,
        None,
        Color::WHITE,
    );
    assert_eq!(
        chunks.iter().map(|c| c.text.as_str()).collect::<String>(),
        "Title"
    );
    let link = "See [link](https://example.com) now.";
    let chunks = to_chunks(
        link,
        &markdown_highlights(link),
        &st,
        true,
        None,
        Color::WHITE,
    );
    assert_eq!(
        chunks.iter().map(|c| c.text.as_str()).collect::<String>(),
        "See link (https://example.com) now."
    );
}

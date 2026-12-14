//! Unit tests.

use super::*;
use serde_json::json;

#[test]
fn chips_are_atomic() {
    let mut e = Editor::new();
    e.insert("see ");
    e.insert_chip(
        "@src/a.ts",
        ChipKind::File,
        json!({"uri": "file:///x/src/a.ts"}),
        true,
    );
    assert_eq!(e.text, "see @src/a.ts ");
    e.left(); // before space
    e.left(); // jumps over chip
    assert_eq!(e.cursor, 4);
    e.right();
    assert_eq!(e.cursor, 13);
    e.backspace(); // deletes whole chip
    assert_eq!(e.text, "see  ");
    assert!(e.chips.is_empty());
    e.undo();
    assert_eq!(e.text, "see @src/a.ts ");
    assert_eq!(e.chips.len(), 1);
}

#[test]
fn paste_collapse_and_roundtrip() {
    let mut e = Editor::new();
    e.paste("a\nb\nc", true);
    assert_eq!(e.text, "[Pasted ~3 lines] ");
    assert_eq!(e.input_text(), "a\nb\nc ");
    let info = e.info();
    assert_eq!(info.pasted.len(), 1);
    assert_eq!(info.pasted[0].source.end, 17.0);
    let mut f = Editor::new();
    f.set(&info);
    assert_eq!(f.chips.len(), 1);
    assert_eq!(f.input_text(), "a\nb\nc ");
    // Pasting the same text right after the chip expands it.
    let mut g = Editor::new();
    g.paste("x\ny\nz", true);
    g.paste("x\ny\nz", true);
    assert_eq!(g.text, "x\ny\nz ");
    let mut h = Editor::new();
    h.paste("short", true);
    assert_eq!(h.text, "short");
}

#[test]
fn visual_movement() {
    let mut e = Editor::new();
    e.insert("hello world foo");
    assert_eq!(e.layout(6).len(), 3);
    assert_eq!(e.cursor_pos(6), (2, 3));
    assert!(e.up(6));
    assert_eq!(e.cursor_pos(6), (1, 3));
    e.buffer_home();
    assert!(!e.up(6));
    e.insert("x\n");
    assert_eq!(e.cursor_pos(40), (1, 0));
    e.word_right();
    assert_eq!(&e.text[..e.cursor], "x\nhello");
    e.delete_word_back();
    assert_eq!(e.text, "x\n world foo");
}

#[test]
fn attachment_numbering() {
    let mut e = Editor::new();
    e.insert_chip(
        "[Image 1]",
        ChipKind::Paste,
        json!({"uri": "data:image/png;base64,AA"}),
        true,
    );
    assert_eq!(e.next_attachment_label("Image"), "[Image 2]");
    let (files, _, _) = e.api_parts();
    assert_eq!(files.len(), 1);
}

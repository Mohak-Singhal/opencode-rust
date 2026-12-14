//! Unit tests.

use super::keys::encode_key;
use super::palette::{render_screen, terminal_palette};
use super::*;
use crate::keymap::Stroke;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use serde_json::Value;

#[test]
fn frames_and_keys() {
    assert_eq!(interaction_frame(80, 24, None), vec![0, 0, 80, 0, 24]);
    assert_eq!(
        interaction_frame(300, 2, Some(b"a")),
        vec![1, 1, 44, 0, 2, b'a']
    );
    assert_eq!(encode_key(&Stroke::ctrl("c")), Some(vec![3]));
    assert_eq!(encode_key(&Stroke::key("return")), Some(b"\r".to_vec()));
    assert_eq!(encode_key(&Stroke::key("up")), Some(b"\x1b[A".to_vec()));
    let mut s = Stroke::key("x");
    s.meta = true;
    assert_eq!(encode_key(&s), Some(b"\x1bx".to_vec()));
}

/// vt100 0.15 panics on these ordinary sequences after a resize (wrapped wide characters then
/// erase-below; a cursor saved before the screen shrank, then restored and written at). The
/// parser runs on the UI thread: the screen is reset instead of the TUI going down.
#[test]
fn emulator_panic_resets_the_screen() {
    let mut st = TermState::new("pty_1");
    st.process("\t\t\tx全角全角全角全角".as_bytes());
    st.set_size(40, 40);
    st.process(b"\x1b[J");
    st.process(b"after");
    assert!(st.parser.screen().contents().contains("after"));
    assert_eq!(st.parser.screen().size(), (40, 40));

    let mut st = TermState::new("pty_2");
    st.set_size(40, 40);
    st.process(b"\x1b[999;999H\x1b7");
    st.set_size(24, 40);
    st.process(b"\x1b8hello");
    st.process(b"\x1b[Hok");
    assert_eq!(st.parser.screen().size(), (24, 40));
    assert!(st.parser.screen().contents().starts_with("ok"));

    // Zero sizes from the server are clamped.
    st.set_size(0, 0);
    st.process(b"x");
    assert_eq!(st.parser.screen().size(), (1, 1));
}

#[test]
fn renders_screen() {
    let doc: serde_json::Value = serde_json::from_str(crate::theme::OPENCODE_V2).unwrap();
    let t = crate::theme::resolve::resolve_document(&doc, crate::theme::Mode::Dark).unwrap();
    let mut p = vt100::Parser::new(3, 10, 0);
    p.process(b"hi \x1b[31mred\x1b[0m");
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
    render_screen(
        &mut buf,
        Rect::new(0, 0, 10, 3),
        p.screen(),
        &t,
        true,
        false,
    );
    assert_eq!(buf[(0, 0)].symbol(), "h");
    assert_eq!(buf[(3, 0)].fg, terminal_palette(&t, true)[1].tui());
    // v2.4.2's new default opencode palette uses hue.red.400 = #ef6c6c.
    assert_eq!(terminal_palette(&t, true)[1].hex(), "#ef6c6c");
    assert_eq!(buf[(1, 0)].bg, t.background.raised.base.tui());
    // `text.faint` defaults to the muted text.
    assert_eq!(t.text.faint, t.text.muted);
}

#[test]
fn transparent_raised_background_keeps_the_terminal_background() {
    let doc: serde_json::Value = serde_json::from_str(crate::theme::OPENCODE_V2).unwrap();
    let mut t = crate::theme::resolve::resolve_document(&doc, crate::theme::Mode::Dark).unwrap();
    t.background.raised.base.a = 0;
    let mut p = vt100::Parser::new(3, 10, 0);
    p.process(b"hi \x1b[41mred\x1b[0m");
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
    render_screen(
        &mut buf,
        Rect::new(0, 0, 10, 3),
        p.screen(),
        &t,
        true,
        false,
    );
    assert_eq!(buf[(0, 0)].bg, ratatui::style::Color::Reset);
    assert_eq!(buf[(5, 2)].bg, ratatui::style::Color::Reset);
    // Explicit cell colors still paint.
    assert_eq!(buf[(3, 0)].bg, terminal_palette(&t, true)[1].tui());
}

//! Scrollback-paging frame goldens (gate H7, `PARITY_TEST_MATRIX.md` "scrollback paging ... goldens").
//!
//! The scroll amounts follow upstream v2.4.6 `packages/tui/src/routes/session/index.tsx:1104-1147`:
//! `session.page.up/down` move by half the transcript height and `session.half.page.up/down` by a quarter. The
//! frames are captured from this port at 100x30 and locked here, so a regression in paging, clamping or the
//! rendered window shows up as a frame diff. Set `OC_TUI_BLESS=1` to rewrite them after an intended change.

use super::tests::render;
use super::*;
use crate::keymap::Stroke;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

const W: u16 = 100;
const H: u16 = 30;

fn frame(app: &mut App) -> String {
    format!("{}\n", render(app, W, H).join("\n"))
}

fn check(name: &str, golden: &str, actual: &str) {
    if std::env::var_os("OC_TUI_BLESS").is_some() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/app/goldens")
            .join(name);
        std::fs::write(&path, actual).unwrap();
        return;
    }
    assert_eq!(actual, golden, "{name} frame changed:\n{actual}");
}

#[test]
fn scrollback_paging_frames_match_goldens() {
    let mut a = super::perf::perf_app();
    let sid = super::perf::long_session(&mut a, 8);
    let mut term = Terminal::new(TestBackend::new(W, H)).unwrap();
    term.draw(|f| a.draw(f)).unwrap();
    a.transcript_complete();
    let _ = a.view(&sid);
    let h = a.transcript_rect.height as usize;
    let pos = |app: &App| app.views.get(&sid).unwrap().scroll_from_bottom;

    let bottom = frame(&mut a);
    check(
        "scrollback-bottom.txt",
        include_str!("goldens/scrollback-bottom.txt"),
        &bottom,
    );

    a.on_key(Stroke::key("pageup"));
    assert_eq!(pos(&a), (h / 2).max(1), "page up moves half the transcript");
    check(
        "scrollback-page-up.txt",
        include_str!("goldens/scrollback-page-up.txt"),
        &frame(&mut a),
    );

    // Half page up is ctrl+alt+u: a quarter of the transcript.
    let mut half = Stroke::key("u");
    half.ctrl = true;
    half.meta = true;
    a.on_key(half);
    assert_eq!(pos(&a), (h / 2).max(1) + (h / 4).max(1));
    check(
        "scrollback-half-page-up.txt",
        include_str!("goldens/scrollback-half-page-up.txt"),
        &frame(&mut a),
    );

    // Paging past the first message clamps at the top.
    for _ in 0..200 {
        a.on_key(Stroke::key("pageup"));
    }
    let top_pos = pos(&a);
    a.on_key(Stroke::key("pageup"));
    assert_eq!(pos(&a), top_pos, "clamped at the top");
    check(
        "scrollback-top.txt",
        include_str!("goldens/scrollback-top.txt"),
        &frame(&mut a),
    );

    // Paging back down returns to the very same bottom frame.
    for _ in 0..200 {
        a.on_key(Stroke::key("pagedown"));
    }
    assert_eq!(pos(&a), 0, "clamped at the bottom");
    assert_eq!(frame(&mut a), bottom, "back at the bottom frame");
    let _ = term;
}

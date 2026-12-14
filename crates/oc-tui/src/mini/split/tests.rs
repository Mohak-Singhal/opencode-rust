//! Tests for the split-footer renderer: scrollback, images, and footer pinning.

use super::*;
use crate::mini::cell::{Color, Glyph};

fn commit(rows: &[&str], width: u16, sonl: bool, tnl: bool) -> Commit {
    let mut buf = Buffer::new(width, rows.len() as u16);
    for (y, r) in rows.iter().enumerate() {
        buf.draw_chunks(
            0,
            y as i32,
            &[super::super::cell::StyledChunk::plain(*r, Color::WHITE)],
            width as usize,
        );
    }
    Commit {
        buf,
        row_columns: width as usize,
        start_on_new_line: sonl,
        trailing_newline: tnl,
        images: vec![],
    }
}

fn picture() -> std::sync::Arc<crate::graphics::Picture> {
    std::sync::Arc::new(
        crate::graphics::decode::decode(include_bytes!("../../graphics/testdata/landscape.png"))
            .unwrap(),
    )
}

fn image_commit() -> Commit {
    let mut c = commit(&["› shot.png", " ", " "], 20, true, false);
    for y in 1..3 {
        for x in 0..4 {
            c.buf.cells[y * 20 + x].glyph = Glyph::Text(" ".into());
        }
    }
    c.images = vec![crate::graphics::snapshot::SnapImage {
        picture: picture(),
        x: 0,
        y: 1,
        width: 4,
        height: 2,
        pixel_width: 40,
        pixel_height: 40,
    }];
    c
}

#[test]
fn scrollback_images_go_out_after_their_last_row() {
    let mut s = Split::new(20, 10, 4, 1);
    s.caps
        .apply_replies(b"\x1b_Gi=31337;OK\x1b\\\x1b[4;200;200t");
    s.enqueue(image_commit());
    s.render(&Buffer::new(20, 4), None);
    let out = String::from_utf8(s.take_output()).unwrap();
    // The image's cells are plain blanks; after its last row the cursor goes back up to its first row.
    assert!(out.contains("\x1b[0m \x1b[0m \x1b[0m \x1b[0m "), "{out:?}");
    let id = s.footer_images.salt + crate::graphics::kitty::IMAGE_ID_MASK + 1;
    assert!(
        out.contains(&format!("\x1b[s\x1b[1A\r\x1b_Ga=t,f=100,i={id},m=0,q=2;")),
        "{out:?}"
    );
    assert!(
        out.contains(&format!(
            "\x1b_Ga=p,i={id},p=1,c=4,r=2,C=1,z=-1073741823,q=2\x1b\\\x1b[u"
        )),
        "{out:?}"
    );
    // The next commit's images take the next ids.
    s.enqueue(image_commit());
    s.render(&Buffer::new(20, 4), None);
    let out = String::from_utf8(s.take_output()).unwrap();
    assert!(out.contains(&format!("i={},", id + 1)), "{out:?}");
}

#[test]
fn scrollback_images_without_graphics_are_text() {
    let mut s = Split::new(20, 10, 4, 1);
    s.enqueue(image_commit());
    s.render(&Buffer::new(20, 4), None);
    let out = String::from_utf8(s.take_output()).unwrap();
    assert!(
        !out.contains("\x1b_G") && !out.contains("\x1bP0;1;0q"),
        "{out:?}"
    );
    assert!(
        crate::graphics::blocks::QUADRANTS[1..]
            .iter()
            .any(|q| out.contains(*q)),
        "{out:?}"
    );
}

#[test]
fn footer_images_follow_the_footer() {
    let mut s = Split::new(20, 10, 4, 10);
    s.caps.apply_replies(b"\x1b[?62;4c\x1b[4;200;200t");
    let footer = Buffer::new(20, 4);
    s.footer_images.next = vec![FooterImage {
        picture: picture(),
        x: 2,
        y: 0,
        width: 6,
        height: 3,
    }];
    s.render(&footer, None);
    let out = String::from_utf8(s.take_output()).unwrap();
    // 96 x 48 fitted in 6 x 3 cells of 10 x 20 pixels: 6 x 2 cells at the box's top, a 60 x 40 sixel.
    let top = s.footer_top();
    assert!(
        out.contains(&format!("\x1b[{top};3H\x1bP0;1;0q\"1;1;60;40")),
        "{out:?}"
    );
    // Unchanged: nothing more.
    s.render(&footer, None);
    let out = String::from_utf8(s.take_output()).unwrap();
    assert!(!out.contains("\x1bP0;1;0q"), "{out:?}");
    s.footer_images.next = vec![];
    s.render(&footer, None);
    let out = String::from_utf8(s.take_output()).unwrap();
    assert!(!out.contains("\x1bP0;1;0q"), "{out:?}");
}

#[test]
fn footer_follows_output_until_pinned() {
    let mut s = Split::new(20, 10, 4, 1);
    assert_eq!(s.footer_top(), 2);
    s.enqueue(commit(&["", "splash"], 20, true, true));
    s.render(&Buffer::new(20, 4), None);
    // Seed row 1 + two rows + the trailing newline row.
    assert_eq!(s.footer_top(), 4);
    for _ in 0..5 {
        s.enqueue(commit(&["a", "b"], 20, true, true));
        s.render(&Buffer::new(20, 4), None);
    }
    assert_eq!(s.footer_top(), 7);
}

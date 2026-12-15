use super::*;

#[test]
fn virtual_marks_are_atomic() {
    let mut t = TextArea::new();
    t.insert_text("see @a.ts now");
    let id = t.create_mark(4, 9, true, 1);
    t.set_cursor_offset(9);
    t.move_left();
    assert_eq!(t.cursor_offset(), 3);
    t.move_right();
    assert_eq!(t.cursor_offset(), 9);
    t.delete_char_backward();
    assert_eq!(t.plain_text(), "see  now");
    assert!(t.marks.iter().all(|m| m.id != id));
}

#[test]
fn insertion_shifts_marks() {
    let mut t = TextArea::new();
    t.insert_text("ab @x cd");
    t.create_mark(3, 5, true, 1);
    t.set_cursor_offset(0);
    t.insert_text("zz");
    assert_eq!((t.marks[0].start, t.marks[0].end), (5, 7));
    assert_eq!(t.get_text_range(5, 7), "@x");
}

#[test]
fn visual_cursor_wraps() {
    let mut t = TextArea::new();
    t.insert_text("hello world");
    assert_eq!(t.visual_cursor(8), (1, 5));
    t.set_cursor_offset(3);
    assert_eq!(t.visual_cursor(8), (0, 3));
    assert!(t.move_down(8));
    assert_eq!(t.visual_cursor(8), (1, 3));
}

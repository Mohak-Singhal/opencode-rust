//! Tests for fuzzy scoring, select filtering, and dialog footers.

use super::*;
use crate::theme::Theme;
use crate::ui::text::seg;
use ratatui::style::Style;

#[test]
fn fuzzy_scores() {
    assert!(fuzzy("mod", "Switch model").unwrap() > 0.8);
    assert!(fuzzy("swm", "Switch model").is_some());
    assert!(fuzzy("xyz", "Switch model").is_none());
    assert!(fuzzy("sw", "Switch") > fuzzy("sw", "aswb"));
}

#[test]
fn select_filter_and_groups() {
    let mut s = Select::new(
        "Commands",
        vec![
            Opt::new("Switch model", "model.list").cat("Agent"),
            Opt::new("New session", "session.new").cat("Session"),
            Opt::new("Switch session", "session.list").cat("Session"),
        ],
    );
    s.flat = true;
    assert_eq!(s.items().len(), 5);
    s.set_filter("session".into());
    let v = s.visible();
    assert_eq!(v.len(), 2);
    assert_eq!(s.items().len(), 2);
    s.move_by(1);
    s.move_by(1);
    assert_eq!(s.selected, 0);
}

#[test]
fn footer_label_first_and_sides() {
    let t = Theme::default();
    let f = Footer {
        children: vec![seg("note", Style::default())],
        secondary: vec![FooterItem::new("copy", "c")],
        primary: vec![FooterItem::new("all projects", "ctrl+a")],
    };
    let rows = footer_lines(&f, 50, false, &t, false);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].text(),
        format!(
            "note  copy c{}all projects ctrl+a",
            " ".repeat(50 - 12 - 19)
        )
    );
    let rows = footer_lines(&f, 50, true, &t, false);
    assert_eq!(
        rows.iter()
            .map(|r| r.text().trim_end().to_string())
            .collect::<Vec<_>>(),
        vec![
            format!("note{}all projects ctrl+a", " ".repeat(50 - 4 - 19)),
            "copy c".to_string()
        ]
    );
}

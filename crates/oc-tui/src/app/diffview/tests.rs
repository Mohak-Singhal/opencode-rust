//! Tests for the diff viewer file tree and name truncation.

use super::*;

#[test]
fn tree_and_chains() {
    let files: Vec<FileDiff> = ["z.md", "a/b/c/y.ts", "a/b/c/x.ts"]
        .iter()
        .map(|f| FileDiff {
            file: f.to_string(),
            ..Default::default()
        })
        .collect();
    let rows = tree_rows(&files);
    assert_eq!(
        rows[0],
        TreeRow {
            depth: 0,
            name: "a/b/c".into(),
            file: None
        }
    );
    assert_eq!(rows[1].name, "x.ts");
    assert_eq!(rows[2].name, "y.ts");
    assert_eq!(
        rows[3],
        TreeRow {
            depth: 0,
            name: "z.md".into(),
            file: Some(0)
        }
    );
    assert_eq!(patch_order(&files), vec![2, 1, 0]);
    assert_eq!(truncate_chain("a/b/c/d", 6), "…/c/d");
    assert_eq!(source_label("working").0, "Uncommitted");
    assert_eq!(FULL_LAYOUT_MIN_WIDTH, 88);
}

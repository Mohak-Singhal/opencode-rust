use super::*;

#[test]
fn status_codes() {
    assert_eq!(kind("??"), Kind::Added);
    assert_eq!(kind("UU"), Kind::Modified);
    assert_eq!(kind("A "), Kind::Added);
    assert_eq!(kind(" D"), Kind::Deleted);
    assert_eq!(kind("AD"), Kind::Modified);
    assert_eq!(kind(" M"), Kind::Modified);
}

#[test]
fn parses_numstat() {
    let parsed = numstat("1\t2\ta.txt\0-\t-\tbin\0bad\0");
    assert_eq!(parsed.len(), 2);
    assert_eq!((parsed[0].1.additions, parsed[0].1.deletions), (1, 2));
    assert_eq!((parsed[1].1.additions, parsed[1].1.deletions), (0, 0));
}

#[test]
fn locale_order() {
    let mut files = vec!["b.txt", "B.txt", "a.txt", "_x", "1.txt", "A.txt"];
    files.sort_by(|a, b| locale_compare(a, b));
    assert_eq!(
        files,
        vec!["_x", "1.txt", "a.txt", "A.txt", "b.txt", "B.txt"]
    );
}

#[test]
fn total_budget_empties_later_patches() {
    let big = "x".repeat(MAX_TOTAL_PATCH_BYTES - 10);
    let row = |file: &str, patch: &str| FileDiff {
        file: file.into(),
        patch: patch.into(),
        additions: 0,
        deletions: 0,
        status: Kind::Modified,
        more: None,
    };
    let rows = apply_total_patch_budget(vec![
        row("a", &big),
        row("b", &"y".repeat(20)),
        row("c", "z"),
    ]);
    assert_eq!(rows[0].patch.len(), big.len());
    assert_eq!(rows[1].patch, patch::empty_patch("b"));
    assert_eq!(rows[2].patch, "z");
}

#[test]
fn serializes_schema_shapes() {
    let base = Base {
        name: "main".into(),
        reference: "origin/main".into(),
        source: BaseSource::Default,
    };
    assert_eq!(
        serde_json::to_string(&base).unwrap(),
        r#"{"name":"main","ref":"origin/main","source":"default"}"#
    );
    let info = Info {
        provider: Some("git".into()),
        branch: Branch {
            current: Some("dev".into()),
            default: None,
        },
    };
    assert_eq!(
        serde_json::to_string(&info).unwrap(),
        r#"{"provider":"git","branch":{"current":"dev"}}"#
    );
    let status = VcsFileStatus {
        file: "a".into(),
        additions: 1,
        deletions: 0,
        status: Kind::Added,
    };
    assert_eq!(
        serde_json::to_string(&status).unwrap(),
        r#"{"file":"a","additions":1,"deletions":0,"status":"added"}"#
    );
}

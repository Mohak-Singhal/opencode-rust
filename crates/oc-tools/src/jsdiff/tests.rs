//! Unit tests for the jsdiff port.

use super::*;

mod more;

#[test]
fn spec_file_diff_example() {
    assert_eq!(
        create_two_files_patch("src/a.txt", "src/a.txt", "a\nb\nc\n", "a\nB\nc\n"),
        "Index: src/a.txt\n===================================================================\n--- src/a.txt\n+++ src/a.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
    );
    assert_eq!(diff_lines_counts("a\nb\nc\n", "a\nB\nc\n"), (1, 1));
}

#[test]
fn empty_before_is_zero_range() {
    assert!(create_two_files_patch("f", "f", "", "x\n").contains("@@ -0,0 +1,1 @@"));
}

/// Recorded from jsdiff 8.0.4 (`applyPatch`, `parsePatch`, `reversePatch`, `structuredPatch`)
/// under Bun 1.4.4.
const APPLY_FIXTURE: &str = r#"[{"a":"a\nb\nc\n","b":"a\nB\nc\n","fwd":"a\nB\nc\n","rev":"a\nb\nc\n","wrong":false,"hunks":[[1,3,1,3]],"sp":[[1,3,1,3]]},{"a":"","b":"x\n","fwd":"x\n","rev":"","wrong":"x\nzzz\n","hunks":[[1,0,1,1]],"sp":[[1,0,1,1]]},{"a":"x\n","b":"","fwd":"","rev":"x\n","wrong":"zzz\n","hunks":[[1,1,1,0]],"sp":[[1,1,1,0]]},{"a":"a\nb","b":"a\nb\n","fwd":"a\nb\n","rev":"a\nb","wrong":false,"hunks":[[1,2,1,2]],"sp":[[1,2,1,2]]},{"a":"a\nb\n","b":"a\nb","fwd":"a\nb","rev":"a\nb\n","wrong":false,"hunks":[[1,2,1,2]],"sp":[[1,2,1,2]]},{"a":"a\r\nb\r\nc\r\n","b":"a\r\nB\r\nc\r\n","fwd":"a\r\nB\r\nc\r\n","rev":"a\r\nb\r\nc\r\n","wrong":false,"hunks":[[1,3,1,3]],"sp":[[1,3,1,3]]},{"a":"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n","b":"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n15\n","fwd":"1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n15\n","rev":"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n","wrong":"zzz\n1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n15\n","hunks":[[1,6,1,6],[10,6,10,6]],"sp":[[1,6,1,6],[10,6,10,6]]}]"#;

#[test]
fn apply_parse_reverse_match_jsdiff() {
    let cases: serde_json::Value = serde_json::from_str(APPLY_FIXTURE).unwrap();
    let ranges = |h: &[PatchHunk]| {
        h.iter()
            .map(|h| serde_json::json!([h.old_start, h.old_lines, h.new_start, h.new_lines]))
            .collect::<Vec<_>>()
    };
    let result = |v: Option<String>| {
        v.map(serde_json::Value::String)
            .unwrap_or(serde_json::Value::Bool(false))
    };
    for c in cases.as_array().unwrap() {
        let (a, b) = (c["a"].as_str().unwrap(), c["b"].as_str().unwrap());
        let patch = create_two_files_patch("f", "f", a, b);
        let parsed = parse_patch(&patch).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            serde_json::Value::Array(ranges(&parsed[0])),
            c["hunks"],
            "{a:?} -> {b:?}"
        );
        assert_eq!(
            serde_json::Value::Array(ranges(&structured_patch(a, b))),
            c["sp"]
        );
        assert_eq!(result(apply_patch_str(a, &patch).unwrap()), c["fwd"]);
        assert_eq!(result(apply_patch(b, &reverse_patch(&parsed[0]))), c["rev"]);
        let wrong = format!("zzz\n{}", a.replace('b', "q"));
        assert_eq!(
            result(apply_patch_str(&wrong, &patch).unwrap()),
            c["wrong"],
            "{a:?} -> {b:?}"
        );
    }
    // A Unix patch on a CRLF file, and a hunk found two lines below its header.
    assert_eq!(
        apply_patch_str(
            "a\r\nb\r\n",
            &create_two_files_patch("f", "f", "a\nb\n", "a\nc\n")
        )
        .unwrap()
        .as_deref(),
        Some("a\r\nc\r\n")
    );
    assert_eq!(
        apply_patch_str(
            "pre\npre2\na\nb\nc\n",
            &create_two_files_patch("f", "f", "a\nb\nc\n", "a\nB\nc\n")
        )
        .unwrap()
        .as_deref(),
        Some("pre\npre2\na\nB\nc\n")
    );
    assert!(parse_patch("@@ -1,2 +1,2 @@\n a\n").is_err());
    assert!(
        apply_patch_str(
            "",
            "--- a\n+++ a\n@@ -1 +1 @@\n-a\n+b\n--- b\n+++ b\n@@ -1 +1 @@\n-a\n+b\n"
        )
        .is_err()
    );
}

#[test]
fn tokenizer_keeps_separators() {
    assert_eq!(tokenize("a\r\nb\nc"), vec!["a\r\n", "b\n", "c"]);
    assert_eq!(tokenize("\n\n"), vec!["\n", "\n"]);
    assert_eq!(tokenize("x\ry"), vec!["x\ry"]);
    assert!(tokenize("").is_empty());
}

#[test]
fn large_insert_is_fast() {
    let a: String = (0..20_000).map(|i| format!("l{i}\n")).collect();
    let b = format!("{a}tail\n");
    assert_eq!(diff_lines_counts(&a, &b), (1, 0));
}

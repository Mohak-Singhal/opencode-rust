//! Expected outputs were produced by running jsonc-parser 3.3.1 itself.
use super::*;
use serde_json::{Value, json};

mod more;

fn check(
    text: &str,
    path: &[Segment],
    value: Option<&Value>,
    formatting: Option<FormattingOptions>,
    expected: Result<String, String>,
) {
    let options = ModifyOptions {
        formatting_options: formatting,
        ..Default::default()
    };
    assert_eq!(apply_modify(text, path, value, &options), expected);
}

#[test]
fn set_existing_property() {
    check(
        "{\n  \"x\": \"y\"\n}",
        &[Segment::Key("x".into())],
        Some(&json!("bar")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"x\": \"bar\"\n}".to_string()),
    );
}

#[test]
fn set_root_value() {
    check(
        "true",
        &[],
        Some(&json!("bar")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("\"bar\"".to_string()),
    );
}

#[test]
fn insert_into_empty_object() {
    check(
        "{}",
        &[Segment::Key("foo".into())],
        Some(&json!("bar")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"foo\": \"bar\"\n}".to_string()),
    );
}

#[test]
fn insert_into_object_with_newline() {
    check(
        "{\n}",
        &[Segment::Key("foo".into())],
        Some(&json!("bar")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"foo\": \"bar\"\n}".to_string()),
    );
}

#[test]
fn insert_after_existing() {
    check(
        "{\n  \"x\": \"y\"\n}",
        &[Segment::Key("foo".into())],
        Some(&json!("bar")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"x\": \"y\",\n  \"foo\": \"bar\"\n}".to_string()),
    );
}

#[test]
fn insert_nested_path_creation() {
    check(
        "{\n  \"x\": \"y\"\n}",
        &[
            Segment::Key("a".into()),
            Segment::Key("b".into()),
            Segment::Key("c".into()),
        ],
        Some(&json!(1)),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok(
            "{\n  \"x\": \"y\",\n  \"a\": {\n    \"b\": {\n      \"c\": 1\n    }\n  }\n}"
                .to_string(),
        ),
    );
}

#[test]
fn insert_into_empty_document() {
    check(
        "",
        &[Segment::Key("shell".into())],
        Some(&json!("/bin/zsh")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"shell\": \"/bin/zsh\"\n}".to_string()),
    );
}

#[test]
fn insert_object_value() {
    check("{\n  \"x\": \"y\"\n}", &[Segment::Key("obj".into())], Some(&json!({"a":[1,true],"b":null})), Some(FormattingOptions { tab_size: 2, insert_spaces: true, ..Default::default() }), Ok("{\n  \"x\": \"y\",\n  \"obj\": {\n    \"a\": [\n      1,\n      true\n    ],\n    \"b\": null\n  }\n}".to_string()));
}

#[test]
fn remove_first_property() {
    check(
        "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}",
        &[Segment::Key("a".into())],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"b\": 2,\n  \"c\": 3\n}".to_string()),
    );
}

#[test]
fn remove_middle_property() {
    check(
        "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}",
        &[Segment::Key("b".into())],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"a\": 1,\n  \"c\": 3\n}".to_string()),
    );
}

#[test]
fn remove_last_property() {
    check(
        "{\n  \"a\": 1,\n  \"b\": 2,\n  \"c\": 3\n}",
        &[Segment::Key("c".into())],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"a\": 1,\n  \"b\": 2\n}".to_string()),
    );
}

#[test]
fn remove_only_property() {
    check(
        "{\n  \"a\": 1\n}",
        &[Segment::Key("a".into())],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n}".to_string()),
    );
}

#[test]
fn remove_missing_property_is_noop() {
    check(
        "{\n  \"a\": 1\n}",
        &[Segment::Key("zz".into())],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"a\": 1\n}".to_string()),
    );
}

#[test]
fn remove_nested_with_comments() {
    check(
        "{\n  // keep\n  \"terminal\": {\n    \"copy_on_select\": true // gone\n  },\n  /* tail */\n  \"x\": 1\n}",
        &[
            Segment::Key("terminal".into()),
            Segment::Key("copy_on_select".into()),
        ],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok(
            "{\n  // keep\n  \"terminal\": { // gone\n  },\n  /* tail */\n  \"x\": 1\n}"
                .to_string(),
        ),
    );
}

#[test]
fn set_preserves_comments() {
    check(
        "// head\n{\n  // c\n  \"a\": 1, // tail\n  /* b */ \"b\": [1, 2, 3]\n}\n",
        &[Segment::Key("a".into())],
        Some(&json!(2)),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("// head\n{\n  // c\n  \"a\": 2, // tail\n  /* b */ \"b\": [1, 2, 3]\n}\n".to_string()),
    );
}

#[test]
fn insert_preserves_comments() {
    check(
        "// head\n{\n  // c\n  \"a\": 1 // tail\n}\n",
        &[Segment::Key("shell".into())],
        Some(&json!("fish")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("// head\n{\n  // c\n  \"a\": 1,\n  \"shell\": \"fish\" // tail\n}\n".to_string()),
    );
}

#[test]
fn array_append() {
    check(
        "{\n  \"x\": [1, 2]\n}",
        &[Segment::Key("x".into()), Segment::Index(-1)],
        Some(&json!(3)),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"x\": [\n    1,\n    2,\n    3\n  ]\n}".to_string()),
    );
}

#[test]
fn array_append_empty() {
    check(
        "{\n  \"x\": []\n}",
        &[Segment::Key("x".into()), Segment::Index(-1)],
        Some(&json!(3)),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"x\": [\n    3\n  ]\n}".to_string()),
    );
}

#[test]
fn array_set_index() {
    check(
        "[1, 2, 3]",
        &[Segment::Index(1)],
        Some(&json!("two")),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("[1, \"two\", 3]".to_string()),
    );
}

#[test]
fn array_remove_first() {
    check(
        "[1, 2, 3]",
        &[Segment::Index(0)],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("[\n  2,\n  3\n]".to_string()),
    );
}

#[test]
fn array_remove_middle() {
    check(
        "[1, 2, 3]",
        &[Segment::Index(1)],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("[\n  1,\n  3\n]".to_string()),
    );
}

#[test]
fn array_remove_last() {
    check(
        "[1, 2, 3]",
        &[Segment::Index(2)],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("[\n  1,\n  23\n]".to_string()),
    );
}

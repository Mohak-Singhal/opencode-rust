//! Expected outputs were produced by running jsonc-parser 3.3.1 itself.
use super::*;
use serde_json::{Value, json};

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

#[test]
fn array_remove_only() {
    check(
        "[1]",
        &[Segment::Index(0)],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("[]".to_string()),
    );
}

#[test]
fn tabs_formatting() {
    check(
        "{\n\t\"a\": {\n\t\t\"b\": true\n\t}\n}",
        &[Segment::Key("a".into()), Segment::Key("c".into())],
        Some(&json!(false)),
        Some(FormattingOptions {
            tab_size: 4,
            insert_spaces: false,
            ..Default::default()
        }),
        Ok("{\n\t\"a\": {\n\t\t\"b\": true,\n\t\t\"c\": false\n\t}\n}".to_string()),
    );
}

#[test]
fn crlf_eol() {
    check(
        "{\r\n  \"a\": 1\r\n}",
        &[Segment::Key("b".into())],
        Some(&json!(2)),
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\r\n  \"a\": 1,\r\n  \"b\": 2\r\n}".to_string()),
    );
}

#[test]
fn trailing_comma_object() {
    check(
        "{\"keybinds\": {\"app_exit\": \"ctrl+c\", \"leader\": \"ctrl+x\",}}",
        &[
            Segment::Key("keybinds".into()),
            Segment::Key("leader".into()),
        ],
        None,
        Some(FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            ..Default::default()
        }),
        Ok("{\n  \"keybinds\": {\n    \"app_exit\": \"ctrl+c\",\n  }\n}".to_string()),
    );
}

#[test]
fn unformatted_raw_edit() {
    check(
        "{\"a\":1}",
        &[Segment::Key("b".into())],
        Some(&json!(2)),
        None,
        Ok("{\"a\":1,\"b\": 2}".to_string()),
    );
}

#[test]
fn format_minified() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: false,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\":1,\"b\":[1,2,{\"c\":3}],\"d\":{}}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n  \"a\": 1,\n  \"b\": [\n    1,\n    2,\n    {\n      \"c\": 3\n    }\n  ],\n  \"d\": {}\n}"
    );
}

#[test]
fn format_keeps_comments() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: false,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\":1, // x\n/* y */ \"b\":2}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n  \"a\": 1, // x\n  /* y */ \"b\": 2\n}"
    );
}

#[test]
fn format_range_only() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: false,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\":1,\n\"b\":{\"c\":2}}";
    assert_eq!(
        apply_edits(
            text,
            &format(
                text,
                Some(Range {
                    offset: 7,
                    length: 5
                }),
                &options
            )
        )
        .unwrap(),
        "{\"a\":1,\n  \"b\":{\"c\":2}}"
    );
}

#[test]
fn format_insert_final_newline() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: true,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\":1}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n  \"a\": 1\n}\n"
    );
}

#[test]
fn format_keep_lines() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: false,
        keep_lines: true,
        eol: None,
    };
    let text = "{\n\"a\":1,\n\n\n\"b\":2}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n  \"a\": 1,\n\n\n  \"b\": 2 }"
    );
}

#[test]
fn format_tabs() {
    let options = FormattingOptions {
        tab_size: 4,
        insert_spaces: false,
        insert_final_newline: false,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\":{\"b\":[1]}}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n\t\"a\": {\n\t\t\"b\": [\n\t\t\t1\n\t\t]\n\t}\n}"
    );
}

#[test]
fn format_error_stops_edits() {
    let options = FormattingOptions {
        tab_size: 2,
        insert_spaces: true,
        insert_final_newline: false,
        keep_lines: false,
        eol: None,
    };
    let text = "{\"a\": tru, \"b\":1}";
    assert_eq!(
        apply_edits(text, &format(text, None, &options)).unwrap(),
        "{\n  \"a\": tru,\n  \"b\": 1\n}"
    );
}

#[test]
fn delete_in_empty_document_errors() {
    let err = modify(
        "",
        &[Segment::Key("a".into())],
        None,
        &ModifyOptions::formatted(),
    )
    .unwrap_err();
    assert_eq!(err, "Can not delete in empty document");
}

#[test]
fn add_index_to_object_errors() {
    let err = modify(
        "{\"a\": 1}",
        &[Segment::Index(0)],
        Some(&json!(1)),
        &ModifyOptions::formatted(),
    )
    .unwrap_err();
    assert_eq!(err, "Can not add property to parent of type object");
    let err = modify(
        "[1]",
        &[Segment::Key("x".into())],
        Some(&json!(1)),
        &ModifyOptions::formatted(),
    )
    .unwrap_err();
    assert_eq!(err, "Can not add index to parent of type array");
}

#[test]
fn insertion_index_controls_position() {
    let first = |_: &[String]| 0usize;
    let options = ModifyOptions {
        formatting_options: Some(FormattingOptions::default()),
        get_insertion_index: Some(&first),
        ..Default::default()
    };
    let out = apply_modify(
        "{\n  \"b\": 1\n}",
        &[Segment::Key("a".into())],
        Some(&json!(0)),
        &options,
    )
    .unwrap();
    assert_eq!(out, "{\n  \"a\": 0,\n  \"b\": 1\n}");
}

#[test]
fn array_insertion_mode_inserts() {
    let options = ModifyOptions {
        formatting_options: Some(FormattingOptions::default()),
        is_array_insertion: true,
        ..Default::default()
    };
    let out = apply_modify("[1, 2]", &[Segment::Index(1)], Some(&json!(9)), &options).unwrap();
    assert_eq!(out, "[\n  1,\n  9,\n  2\n]");
}

#[test]
fn apply_edits_rejects_overlap() {
    let edits = vec![
        Edit {
            offset: 0,
            length: 3,
            content: "x".into(),
        },
        Edit {
            offset: 1,
            length: 1,
            content: "y".into(),
        },
    ];
    assert_eq!(apply_edits("abcd", &edits).unwrap_err(), "Overlapping edit");
}

#[test]
fn scanner_finds_comma_between_offsets() {
    // Mirrors cli/src/config/migrate.ts findComma.
    let text = "{\"a\": 1 /* , */ , \"b\": 2}";
    let mut scanner = create_scanner(text, false);
    scanner.set_position(7);
    let mut found = None;
    loop {
        scanner.scan();
        let offset = scanner.get_token_offset();
        if scanner.get_token_length() == 0 || offset >= 18 {
            break;
        }
        if text.as_bytes()[offset] == b',' {
            found = Some(offset);
            break;
        }
    }
    assert_eq!(found, Some(16));
}

#[test]
fn scanner_tokens_and_values() {
    let mut scanner = create_scanner("{\"a\\u00e9\": -1.5e3, // c\n true}", true);
    let mut tokens = vec![];
    loop {
        let token = scanner.scan();
        tokens.push((token, scanner.get_token_value().to_string()));
        if token == SyntaxKind::EOF {
            break;
        }
    }
    assert_eq!(
        tokens,
        vec![
            (SyntaxKind::OpenBraceToken, "".into()),
            (SyntaxKind::StringLiteral, "a\u{e9}".into()),
            (SyntaxKind::ColonToken, "".into()),
            (SyntaxKind::NumericLiteral, "-1.5e3".into()),
            (SyntaxKind::CommaToken, "".into()),
            (SyntaxKind::TrueKeyword, "true".into()),
            (SyntaxKind::CloseBraceToken, "".into()),
            (SyntaxKind::EOF, "".into()),
        ]
    );
}

#[test]
fn surrogate_pair_escapes_combine() {
    let (value, errors) = parse("\"\\ud83d\\ude00\"", ParseOptions::default());
    assert!(errors.is_empty());
    assert_eq!(value, Some(json!("\u{1F600}")));
}

#[test]
fn parse_tolerates_comments_and_trailing_commas() {
    let options = ParseOptions {
        allow_trailing_comma: true,
        ..Default::default()
    };
    let (value, errors) = parse(
        "// c\n{\"a\": [1, 2,], /* x */ \"b\": {\"c\": null,},}",
        options,
    );
    assert!(errors.is_empty());
    assert_eq!(value, Some(json!({"a": [1, 2], "b": {"c": null}})));
    let (_, errors) = parse("{\"a\": 1,}", ParseOptions::default());
    assert_eq!(
        errors.iter().map(|e| e.error).collect::<Vec<_>>(),
        vec![
            ParseErrorCode::PropertyNameExpected,
            ParseErrorCode::ValueExpected
        ]
    );
    let (value, errors) = parse("", ParseOptions::default());
    assert_eq!(value, None);
    assert_eq!(errors[0].error, ParseErrorCode::ValueExpected);
}

#[test]
fn duplicate_keys_keep_first_position_last_value() {
    let (value, _) = parse("{\"a\": 1, \"b\": 2, \"a\": 3}", ParseOptions::default());
    assert_eq!(
        serde_json::to_string(&value.unwrap()).unwrap(),
        "{\"a\":3,\"b\":2}"
    );
}

#[test]
fn tree_offsets_and_lookup() {
    let text = "{\n  \"keybinds\": {\"x\": 1, \"y\": [true]}\n}";
    let tree = parse_tree(text).unwrap();
    let root = tree.node(tree.root);
    assert_eq!(
        (root.kind, root.offset, root.length),
        (NodeType::Object, 0, text.len())
    );
    let y = find_node_at_location(
        &tree,
        tree.root,
        &["keybinds".into(), "y".into(), Segment::Index(0)],
    )
    .unwrap();
    assert_eq!(tree.node(y).value, Some(json!(true)));
    assert_eq!(
        get_node_path(&tree, y),
        vec![
            Segment::Key("keybinds".into()),
            "y".into(),
            Segment::Index(0)
        ]
    );
    let property = tree.node(tree.node(tree.root).children[0]);
    assert_eq!(property.kind, NodeType::Property);
    assert_eq!(property.colon_offset, Some(14));
    assert_eq!(
        get_node_value(&tree, tree.root),
        Some(json!({"keybinds": {"x": 1, "y": [true]}}))
    );
    assert!(find_node_at_location(&tree, tree.root, &["missing".into()]).is_none());
}

#[test]
fn multibyte_text_uses_byte_offsets() {
    let text = "{\n  \"a\": \"é漢\"\n}";
    let out = apply_modify(
        text,
        &["b".into()],
        Some(&json!("ü")),
        &ModifyOptions::formatted(),
    )
    .unwrap();
    assert_eq!(out, "{\n  \"a\": \"é漢\",\n  \"b\": \"ü\"\n}");
    let out = apply_modify(text, &["a".into()], None, &ModifyOptions::formatted()).unwrap();
    assert_eq!(out, "{\n}");
}

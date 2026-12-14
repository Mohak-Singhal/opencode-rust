//! Unit tests for `repair`.

use super::*;
use serde_json::json;

// Ported from upstream `packages/core/test/plugin/tool-input-repair.test.ts`.

fn object(properties: Value, required: Option<Value>) -> Value {
    let mut schema = json!({ "type": "object", "properties": properties });
    if let Some(required) = required {
        schema["required"] = required;
    }
    schema
}

fn with(mut schema: Value, extra: Value) -> Value {
    for (key, value) in extra.as_object().unwrap() {
        schema[key] = value.clone();
    }
    schema
}

#[test]
fn preserves_valid_input_nested_containers_and_unknown_properties() {
    let input =
        json!({ "count": 2, "nested": { "enabled": true }, "items": [2, 3], "extra": "keep" });
    let schema = object(
        json!({
            "count": { "type": "integer" },
            "nested": object(json!({ "enabled": { "type": "boolean" } }), None),
            "items": { "type": "array", "items": { "type": "number" } },
        }),
        None,
    );
    assert_eq!(repair_input(&input, &schema), input);
}

#[test]
fn parses_root_objects_and_repairs_nested_stringified_containers() {
    let schema = object(
        json!({
            "count": { "type": "integer" },
            "item": object(json!({ "enabled": { "type": "boolean" } }), None),
            "list": { "type": "array", "items": { "type": "integer" } },
        }),
        None,
    );
    assert_eq!(
        repair_input(
            &json!(r#"{"count":"2","item":"{\"enabled\":\"false\"}","list":"[\"3\"]"}"#),
            &schema
        ),
        json!({ "count": 2, "item": { "enabled": false }, "list": [3] })
    );
    assert_eq!(repair_input(&json!("{broken"), &schema), json!("{broken"));
    assert_eq!(repair_input(&json!("[]"), &schema), json!("[]"));
    assert_eq!(repair_input(&Value::Null, &schema), Value::Null);
}

#[test]
fn removes_extras_only_from_explicitly_closed_objects() {
    let input = json!({
        "known": "2",
        "extra": true,
        "closed": { "keep": "3", "extra": true },
        "open": { "keep": "4", "extra": true },
        "items": [{ "keep": "5", "extra": true }],
    });
    let schema = with(
        object(
            json!({
                "known": { "type": "integer" },
                "closed": with(object(json!({ "keep": { "type": "integer" } }), None), json!({ "additionalProperties": false })),
                "open": object(json!({ "keep": { "type": "integer" } }), None),
                "items": {
                    "type": "array",
                    "items": with(object(json!({ "keep": { "type": "integer" } }), None), json!({ "additionalProperties": false })),
                },
            }),
            None,
        ),
        json!({ "additionalProperties": false }),
    );
    assert_eq!(
        repair_input(&input, &schema),
        json!({ "known": 2, "closed": { "keep": 3 }, "open": { "keep": 4, "extra": true }, "items": [{ "keep": 5 }] })
    );
    assert_eq!(
        repair_input(
            &json!({ "extra": true }),
            &with(
                object(json!({}), None),
                json!({ "additionalProperties": false })
            )
        ),
        json!({})
    );
}

#[test]
fn preserves_unknown_keys_when_patterned_ownership_cannot_be_determined() {
    let input = json!({ "known": 1, "match": "2", "extra": true });
    let schema = with(
        object(json!({ "known": { "type": "integer" } }), None),
        json!({ "additionalProperties": false, "patternProperties": { "^match$": { "type": "integer" } } }),
    );
    assert_eq!(repair_input(&input, &schema), input);
}

#[test]
fn preserves_properties_that_may_belong_to_composed_object_schemas() {
    let input = json!({ "name": "example", "extra": true });
    for keyword in ["allOf", "anyOf", "oneOf"] {
        let mut schema = json!({ "type": "object", "additionalProperties": false });
        schema[keyword] = json!([object(json!({ "name": { "type": "string" } }), None)]);
        assert_eq!(repair_input(&input, &schema), input, "{keyword}");
    }
}

#[test]
fn removes_only_optional_nonnullable_nulls_and_non_object_empty_placeholders() {
    let input = json!({
        "optional": null,
        "required": null,
        "nullable": null,
        "union": null,
        "constant": null,
        "permissive": null,
        "referenced": null,
        "placeholder": {},
        "array": {},
        "requiredPlaceholder": {},
        "object": {},
        "unknown": null,
    });
    let schema = object(
        json!({
            "optional": { "type": "string" },
            "required": { "type": "string" },
            "nullable": { "type": "string", "nullable": true },
            "union": { "anyOf": [{ "type": "integer" }, { "type": "null" }] },
            "constant": { "anyOf": [{ "type": "integer" }, { "const": null }] },
            "permissive": { "anyOf": [{ "type": "integer" }, true] },
            "referenced": { "anyOf": [{ "type": "integer" }, { "$ref": "#/$defs/nullable" }] },
            "placeholder": { "type": "integer" },
            "array": { "type": "array", "items": { "type": "string" } },
            "requiredPlaceholder": { "type": "boolean" },
            "object": { "type": "object" },
            "unknown": {},
        }),
        Some(json!(["required", "requiredPlaceholder"])),
    );
    let output = repair_input(&input, &schema);
    assert_eq!(
        output,
        json!({
            "required": null,
            "nullable": null,
            "union": null,
            "constant": null,
            "permissive": null,
            "referenced": null,
            "requiredPlaceholder": {},
            "object": {},
            "unknown": null,
        })
    );
    // Key order follows the input.
    assert_eq!(
        output.as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "required",
            "nullable",
            "union",
            "constant",
            "permissive",
            "referenced",
            "requiredPlaceholder",
            "object",
            "unknown"
        ]
    );
}

#[test]
fn preserves_nulls_whose_validity_is_hidden_inside_compositions() {
    let input =
        json!({ "wrapped": null, "enumerated": null, "permissive": null, "constant": null });
    let schema = object(
        json!({
            "wrapped": { "anyOf": [{ "type": ["string", "null"] }] },
            "enumerated": { "anyOf": [{ "enum": [null, "keep"] }] },
            "permissive": { "anyOf": [{}] },
            "constant": { "type": "string", "const": "keep" },
        }),
        None,
    );
    assert_eq!(repair_input(&input, &schema), input);
}

#[test]
fn preserves_optional_looking_nulls_when_the_parent_composes_requirements() {
    let input = json!({ "value": null });
    let schema = with(
        object(json!({ "value": { "type": "string" } }), None),
        json!({ "allOf": [{ "required": ["value"] }] }),
    );
    assert_eq!(repair_input(&input, &schema), input);
}

#[test]
fn coerces_numeric_and_boolean_strings_while_preserving_invalid_and_existing_values() {
    let input = json!({
        "number": "1.5",
        "integer": "42",
        "enabled": "true",
        "disabled": "false",
        "valid": 3,
        "empty": " ",
        "infinite": "Infinity",
        "fractional": "1.5",
        "unsafe": "9007199254740992",
        "uppercase": "TRUE",
    });
    let schema = object(
        json!({
            "number": { "type": "number" },
            "integer": { "type": "integer" },
            "enabled": { "type": "boolean" },
            "disabled": { "type": "boolean" },
            "valid": { "type": "integer" },
            "empty": { "type": "number" },
            "infinite": { "type": "number" },
            "fractional": { "type": "integer" },
            "unsafe": { "type": "integer" },
            "uppercase": { "type": "boolean" },
        }),
        None,
    );
    let mut expected = input.clone();
    expected["number"] = json!(1.5);
    expected["integer"] = json!(42);
    expected["enabled"] = json!(true);
    expected["disabled"] = json!(false);
    assert_eq!(repair_input(&input, &schema), expected);
}

#[test]
fn wraps_compatible_scalars_after_repairing_array_items() {
    let input = json!({
        "text": "one",
        "integer": "42",
        "boolean": "false",
        "item": "{\"count\":\"2\"}",
        "incompatible": 2,
        "fractional": 1.5,
        "unconstrained": "4",
    });
    let schema = object(
        json!({
            "text": { "type": "array", "items": { "type": "string" } },
            "integer": { "type": "array", "items": { "type": "integer" } },
            "boolean": { "type": "array", "items": { "type": "boolean" } },
            "item": { "type": "array", "items": object(json!({ "count": { "type": "integer" } }), None) },
            "incompatible": { "type": "array", "items": { "type": "string" } },
            "fractional": { "type": "array", "items": { "type": "integer" } },
            "unconstrained": { "type": "array" },
        }),
        None,
    );
    assert_eq!(
        repair_input(&input, &schema),
        json!({
            "text": ["one"],
            "integer": [42],
            "boolean": [false],
            "item": [{ "count": 2 }],
            "incompatible": 2,
            "fractional": 1.5,
            "unconstrained": "4",
        })
    );
}

#[test]
fn repairs_nested_question_like_inputs() {
    let input = json!({
        "questions": [{ "question": "Pick one", "multiple": "false", "options": { "label": "First", "description": null } }],
    });
    let schema = object(
        json!({
            "questions": {
                "type": "array",
                "items": object(
                    json!({
                        "question": { "type": "string" },
                        "multiple": { "type": "boolean" },
                        "options": {
                            "type": "array",
                            "items": object(json!({ "label": { "type": "string" }, "description": { "type": "string" } }), Some(json!(["label"]))),
                        },
                    }),
                    None,
                ),
            },
        }),
        None,
    );
    assert_eq!(
        repair_input(&input, &schema),
        json!({ "questions": [{ "question": "Pick one", "multiple": false, "options": [{ "label": "First" }] }] })
    );
}

#[test]
fn repairs_unique_nullable_alternatives_while_preserving_accepted_union_values() {
    let input = json!({
        "number": "2",
        "boolean": "false",
        "nullable": null,
        "typed": "3",
        "typedBoolean": "true",
        "accepted": "4",
        "valid": 5,
    });
    let schema = object(
        json!({
            "number": { "anyOf": [{ "type": "number" }, { "type": "null" }] },
            "boolean": { "oneOf": [{ "type": "boolean" }, { "type": "null" }] },
            "nullable": { "anyOf": [{ "type": "number" }, { "type": "null" }] },
            "typed": { "type": ["integer", "null"] },
            "typedBoolean": { "type": ["boolean", "null"] },
            "accepted": { "anyOf": [{ "type": "string" }, { "type": "number" }] },
            "valid": { "type": ["number", "null"] },
        }),
        None,
    );
    let mut expected = input.clone();
    expected["number"] = json!(2);
    expected["boolean"] = json!(false);
    expected["typed"] = json!(3);
    expected["typedBoolean"] = json!(true);
    assert_eq!(repair_input(&input, &schema), expected);
}

#[test]
fn repairs_tuple_positions_and_rest_items() {
    let input = json!({ "prefix": ["2", "false", "3"], "draft": "[\"4\",\"true\"]", "valid": [2, false], "scalar": "5" });
    let schema = object(
        json!({
            "prefix": { "type": "array", "prefixItems": [{ "type": "integer" }, { "type": "boolean" }], "items": { "type": "number" } },
            "draft": { "type": "array", "items": [{ "type": "integer" }, { "type": "boolean" }] },
            "valid": { "type": "array", "prefixItems": [{ "type": "integer" }, { "type": "boolean" }] },
            "scalar": { "type": "array", "prefixItems": [{ "type": "integer" }] },
        }),
        None,
    );
    assert_eq!(
        repair_input(&input, &schema),
        json!({ "prefix": [2, false, 3], "draft": [4, true], "valid": [2, false], "scalar": "5" })
    );
}

#[test]
fn repairs_typed_dictionaries_and_straightforward_local_references() {
    let input = json!({
        "modern": "2",
        "legacy": "false",
        "nested": { "count": "3" },
        "dictionary": { "first": "4" },
        "missing": "5",
        "pointer": "6",
        "escaped": "7",
    });
    let schema = with(
        object(
            json!({
                "modern": { "$ref": "#/$defs/integer" },
                "legacy": { "$ref": "#/definitions/boolean" },
                "nested": { "$ref": "#/$defs/nested" },
                "dictionary": { "type": "object", "additionalProperties": { "$ref": "#/$defs/integer" } },
                "missing": { "$ref": "#/$defs/missing" },
                "pointer": { "$ref": "#/$defs/nested/properties/count" },
                "escaped": { "$ref": "#/$defs/a~1b~0c" },
            }),
            None,
        ),
        json!({
            "$defs": {
                "integer": { "type": "integer" },
                "a/b~c": { "type": "integer" },
                "nested": object(json!({ "count": { "$ref": "#/$defs/integer" } }), None),
            },
            "definitions": { "boolean": { "type": "boolean" } },
        }),
    );
    assert_eq!(
        repair_input(&input, &schema),
        json!({
            "modern": 2,
            "legacy": false,
            "nested": { "count": 3 },
            "dictionary": { "first": 4 },
            "missing": "5",
            "pointer": "6",
            "escaped": 7,
        })
    );
}

#[test]
fn leaves_ambiguous_unions_compositions_and_unsupported_roots_unchanged() {
    let input = json!({ "numeric": "2", "objects": { "value": "3" }, "both": "4", "composed": "5", "unknown": "6" });
    let schema = object(
        json!({
            "numeric": { "anyOf": [{ "type": "number" }, { "type": "integer" }] },
            "objects": {
                "oneOf": [
                    object(json!({ "value": { "type": "integer" } }), Some(json!(["value"]))),
                    object(json!({ "value": { "type": "number" } }), Some(json!(["value"]))),
                ],
            },
            "both": { "anyOf": [{ "type": "integer" }], "oneOf": [{ "type": "integer" }] },
            "composed": { "allOf": [{ "type": "integer" }] },
            "unknown": {},
        }),
        None,
    );
    assert_eq!(repair_input(&input, &schema), input);
    assert_eq!(
        repair_input(
            &input,
            &json!({ "properties": { "numeric": { "type": "integer" } } })
        ),
        input
    );
    assert_eq!(
        repair_input(
            &input,
            &json!({ "allOf": [object(json!({ "numeric": { "type": "integer" } }), None)] })
        ),
        input
    );
}

// Rust-only cases.

#[test]
fn stops_below_the_depth_limit() {
    // depth 0 root, each nested object property adds one; past depth 6 values are kept.
    let mut schema = json!({ "type": "integer" });
    for _ in 0..7 {
        schema = object(json!({ "n": schema }), None);
    }
    let mut input = json!("1");
    for _ in 0..7 {
        input = json!({ "n": input });
    }
    assert_eq!(repair_input(&input, &schema), input);
    let mut schema = json!({ "type": "integer" });
    for _ in 0..6 {
        schema = object(json!({ "n": schema }), None);
    }
    let mut input = json!("1");
    let mut expected = json!(1);
    for _ in 0..6 {
        input = json!({ "n": input });
        expected = json!({ "n": expected });
    }
    assert_eq!(repair_input(&input, &schema), expected);
}

#[test]
fn json_strings_read_numbers_like_javascript() {
    let schema = object(
        json!({ "count": { "type": "integer" }, "size": { "type": "number" } }),
        None,
    );
    assert_eq!(
        repair_input(&json!("{\"count\":2.0,\"size\":1e2}"), &schema),
        json!({ "count": 2, "size": 100 })
    );
    assert_eq!(
        repair_input(&json!(" {\"count\":\"0x10\"} "), &schema),
        json!({ "count": 16 })
    );
    assert_eq!(
        repair_input(&json!({ "count": "-0" }), &schema),
        json!({ "count": 0 })
    );
}

#[test]
fn number_conversion_matches_javascript() {
    let cases: [(&str, f64); 18] = [
        ("42", 42.0),
        (" 1.5\n", 1.5),
        ("+5", 5.0),
        ("-0", -0.0),
        (".5", 0.5),
        ("5.", 5.0),
        ("1e3", 1000.0),
        ("1E-2", 0.01),
        ("0x1A", 26.0),
        ("0b101", 5.0),
        ("0o17", 15.0),
        ("\u{FEFF}7\u{3000}", 7.0),
        ("Infinity", f64::INFINITY),
        ("-Infinity", f64::NEG_INFINITY),
        ("00012", 12.0),
        ("1e400", f64::INFINITY),
        ("", 0.0),
        ("9007199254740993", 9007199254740992.0),
    ];
    for (text, expected) in cases {
        assert_eq!(js_number(text), expected, "{text:?}");
    }
    for text in [
        "abc", "1_000", "-0x10", "0x", "1e", "e5", ".", "inf", "NaN", "infinity", "1.2.3", "TRUE",
        "0x1G",
    ] {
        assert!(js_number(text).is_nan(), "{text:?}");
    }
    assert!(js_number("-0").is_sign_negative());
    assert_eq!(number(-0.0), Value::from(0));
    assert_eq!(number(1.5), Value::from(1.5));
}

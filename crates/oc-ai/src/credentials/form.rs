//! Form field validation used by integration methods (`packages/core/src/form.ts` `validateFields` /
//! `validateAnswer`). Fields and answers are kept as raw JSON (`Form.Field[]`, `Form.Answer`) so their wire
//! shape is preserved exactly.

use serde_json::{Map, Value};

/// `Form.Answer`: field key → string | number | boolean | string[].
pub type FormAnswer = Map<String, Value>;

fn key_of(field: &Value) -> &str {
    field.get("key").and_then(Value::as_str).unwrap_or("")
}

fn type_of(field: &Value) -> &str {
    field.get("type").and_then(Value::as_str).unwrap_or("")
}

fn is_true(field: &Value, name: &str) -> bool {
    field.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn options(field: &Value) -> Option<Vec<&str>> {
    field.get("options").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(|o| o.get("value").and_then(Value::as_str))
            .collect()
    })
}

/// Create-time validation (`validateFields`). Returns the first problem.
pub fn validate_fields(fields: &[Value]) -> Option<String> {
    if fields.is_empty() {
        return Some("Form must have at least one field".into());
    }
    let mut earlier: Vec<&Value> = Vec::new();
    let mut keys = std::collections::HashSet::new();
    for field in fields {
        let key = key_of(field);
        if !keys.insert(key.to_string()) {
            return Some(format!("Duplicate form field key: {key}"));
        }
        if type_of(field) == "external" {
            continue;
        }
        for when in field
            .get("when")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let target_key = when.get("key").and_then(Value::as_str).unwrap_or("");
            let Some(target) = earlier.iter().rev().find(|f| key_of(f) == target_key) else {
                return Some(format!(
                    "Form field condition must reference an earlier field: {key} -> {target_key}"
                ));
            };
            if let Some(invalid) = validate_when(when, target) {
                return Some(format!("{invalid}: {key} -> {target_key}"));
            }
        }
        earlier.push(field);
    }
    None
}

fn validate_when(when: &Value, target: &Value) -> Option<&'static str> {
    let value = when.get("value").unwrap_or(&Value::Null);
    match type_of(target) {
        "boolean" => {
            (!value.is_boolean()).then_some("Form field condition value must be a boolean")
        }
        "number" | "integer" => {
            (!value.is_number()).then_some("Form field condition value must be a number")
        }
        kind => {
            let Some(value) = value.as_str() else {
                return Some("Form field condition value must be a string");
            };
            let opts = options(target);
            let closed = if kind == "multiselect" {
                !is_true(target, "custom")
            } else {
                opts.is_some() && !is_true(target, "custom")
            };
            if closed && !opts.unwrap_or_default().contains(&value) {
                return Some("Form field condition value must be one of the field's options");
            }
            None
        }
    }
}

fn is_active(field: &Value, answer: &FormAnswer) -> bool {
    let Some(conditions) = field.get("when").and_then(Value::as_array) else {
        return true;
    };
    conditions.iter().all(|when| {
        let key = when.get("key").and_then(Value::as_str).unwrap_or("");
        let expected = when.get("value").unwrap_or(&Value::Null);
        let Some(value) = answer.get(key) else {
            return false;
        };
        let hit = match value {
            Value::Array(items) => items.iter().any(|item| item == expected),
            other => other == expected,
        };
        if when.get("op").and_then(Value::as_str) == Some("eq") {
            hit
        } else {
            !hit
        }
    })
}

/// Answer validation (`validateAnswer`). Returns the first problem.
pub fn validate_answer(fields: &[Value], answer: &FormAnswer) -> Option<String> {
    for key in answer.keys() {
        if !fields.iter().any(|f| key_of(f) == key) {
            return Some(format!("Unknown form field: {key}"));
        }
    }
    for field in fields {
        let key = key_of(field);
        let value = answer.get(key);
        if type_of(field) == "external" {
            if value != Some(&Value::Bool(true)) {
                return Some(format!("External form field must be acknowledged: {key}"));
            }
            continue;
        }
        let active = is_active(field, answer);
        let Some(value) = value else {
            if is_true(field, "required") && active {
                return Some(format!("Missing required form field: {key}"));
            }
            continue;
        };
        if !active {
            return Some(format!("Form field is not active: {key}"));
        }
        if let Some(invalid) = validate_field(field, value) {
            return Some(invalid);
        }
    }
    None
}

fn validate_field(field: &Value, value: &Value) -> Option<String> {
    oc_util::form_validation::field_issue(
        field,
        value,
        oc_util::form_validation::Profile::Integration,
    )
}

/// Validates a method form + answer the way `oauth.connect` / `connection.key` do.
pub fn check(fields: Option<&[Value]>, answer: &FormAnswer) -> Option<String> {
    let fields = fields?;
    validate_fields(fields).or_else(|| validate_answer(fields, answer))
}

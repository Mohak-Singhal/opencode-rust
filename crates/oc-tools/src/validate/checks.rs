//! Structural schema checks dispatching on keyword groups (extracted from
//! `validate.rs`; used by `check` there).

use serde_json::{Map, Value};
use std::cmp::Ordering;

use super::{
    Flavor, Issue, PathSegment, check, describe, is_safe_integer, matches_type, type_names,
};
use crate::util::js;

pub(super) fn matches_base_type(schema: &Value, value: &Value) -> bool {
    let names = type_names(schema);
    names.is_empty() || names.iter().any(|n| matches_type(n, value))
}

pub(super) fn check_union(
    root: &Value,
    schema: &Value,
    members: &[Value],
    value: &Value,
    path: &mut Vec<PathSegment>,
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let mut candidates = Vec::new();
    for member in members {
        let mut nested = Vec::new();
        check(root, member, value, path, flavor, &mut nested);
        if nested.is_empty() {
            return;
        }
        candidates.push((member, nested));
    }
    // Members whose base type matches report their own issues.
    let typed: Vec<_> = candidates
        .iter()
        .filter(|(member, _)| !type_names(member).is_empty() && matches_base_type(member, value))
        .collect();
    // Every member whose base type matches reports its issues, in member order (Effect's `AnyOf` issue).
    if !typed.is_empty() {
        for (_, nested) in typed {
            issues.extend(nested.iter().cloned());
        }
        return;
    }
    issues.push(Issue::new(
        path.clone(),
        format!("Expected {}", describe(root, schema)),
    ));
}

pub(super) fn check_object(
    root: &Value,
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    path: &mut Vec<PathSegment>,
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let empty = Map::new();
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    for (key, property) in properties {
        path.push(PathSegment::Key(key.clone()));
        match object.get(key) {
            Some(item) => check(root, property, item, path, flavor, issues),
            None => {
                if required.contains(&key.as_str()) {
                    issues.push(Issue::new(path.clone(), "Missing key"));
                }
            }
        }
        path.pop();
    }
    for key in &required {
        if properties.contains_key(*key) {
            continue;
        }
        if !object.contains_key(*key) {
            path.push(PathSegment::Key(key.to_string()));
            issues.push(Issue::new(path.clone(), "Missing key"));
            path.pop();
        }
    }
    if let Some(additional) = schema.get("additionalProperties").filter(|v| v.is_object()) {
        for (key, item) in object {
            if properties.contains_key(key) {
                continue;
            }
            path.push(PathSegment::Key(key.clone()));
            check(root, additional, item, path, flavor, issues);
            path.pop();
        }
    }
}

pub(super) fn check_array(
    root: &Value,
    schema: &Map<String, Value>,
    items: &[Value],
    path: &mut Vec<PathSegment>,
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let before = issues.len();
    if let Some(item_schema) = schema.get("items").filter(|v| v.is_object()) {
        for (index, item) in items.iter().enumerate() {
            path.push(PathSegment::Index(index));
            check(root, item_schema, item, path, flavor, issues);
            path.pop();
        }
    }
    if issues.len() > before {
        return;
    }
    if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
        && (items.len() as u64) < min
    {
        issues.push(Issue::new(
            path.clone(),
            format!("Expected a value with a length of at least {min}"),
        ));
    }
    if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
        && (items.len() as u64) > max
    {
        issues.push(Issue::new(
            path.clone(),
            format!("Expected a value with a length of at most {max}"),
        ));
    }
    if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
        let mut seen: Vec<&Value> = Vec::new();
        for item in items {
            if seen.contains(&item) {
                issues.push(Issue::new(
                    path.clone(),
                    "Expected an array with unique items",
                ));
                break;
            }
            seen.push(item);
        }
    }
}

pub(super) fn check_string(
    schema: &Map<String, Value>,
    text: &str,
    path: &mut [PathSegment],
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let points = text.chars().count() as u64;
    // Effect's `isMinLength`/`isMaxLength` count UTF-16 code units; JSON Schema counts code points.
    let units = js::utf16_len(text) as u64;
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64) {
        let failed = if min == 1 || flavor == Flavor::Effect {
            units < min
        } else {
            points < min
        };
        if failed {
            if min == 1 || flavor == Flavor::Effect {
                issues.push(Issue::new(
                    path.to_vec(),
                    format!("Expected a value with a length of at least {min}"),
                ));
            } else {
                issues.push(Issue::new(
                    path.to_vec(),
                    format!("Expected a string with at least {min} code points"),
                ));
            }
        }
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64) {
        if flavor == Flavor::Effect {
            if units > max {
                issues.push(Issue::new(
                    path.to_vec(),
                    format!("Expected a value with a length of at most {max}"),
                ));
            }
        } else if points > max {
            issues.push(Issue::new(
                path.to_vec(),
                format!("Expected a string with at most {max} code points"),
            ));
        }
    }
    if flavor == Flavor::Effect
        && let Some(Value::String(pattern)) = schema.get("pattern")
    {
        let literal = pattern
            .strip_prefix('^')
            .filter(|rest| !rest.chars().any(|c| "\\.^$|?*+()[]{}".contains(c)));
        match literal {
            Some(prefix) => {
                if !text.starts_with(prefix) {
                    issues.push(Issue::new(
                        path.to_vec(),
                        format!("Expected a string starting with {}", js::quote(prefix)),
                    ));
                }
            }
            None => {
                if let Ok(re) = oc_util::regex_cache::get(pattern)
                    && !re.is_match(text)
                {
                    issues.push(Issue::new(
                        path.to_vec(),
                        format!("Expected a string matching the RegExp {pattern}"),
                    ));
                }
            }
        }
    }
}

pub(super) fn check_number(
    schema: &Map<String, Value>,
    integer: bool,
    value: f64,
    path: &mut [PathSegment],
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let num = |key: &str| schema.get(key).and_then(Value::as_f64);
    if integer && !is_safe_integer(value) {
        issues.push(Issue::new(path.to_vec(), "Expected an integer"));
    }
    let minimum = num("minimum");
    let maximum = num("maximum");
    if flavor == Flavor::Effect
        && let (Some(min), Some(max)) = (minimum, maximum)
    {
        if !(value >= min && value <= max) {
            issues.push(Issue::new(
                path.to_vec(),
                format!(
                    "Expected a value between {} and {}",
                    js::number(min),
                    js::number(max)
                ),
            ));
        }
        check_exclusive(schema, value, path, issues);
        check_multiple(schema, value, path, issues);
        return;
    }
    if let Some(min) = minimum
        && matches!(value.partial_cmp(&min), None | Some(Ordering::Less))
    {
        issues.push(Issue::new(
            path.to_vec(),
            format!(
                "Expected a value greater than or equal to {}",
                js::number(min)
            ),
        ));
    }
    if let Some(max) = maximum
        && matches!(value.partial_cmp(&max), None | Some(Ordering::Greater))
    {
        issues.push(Issue::new(
            path.to_vec(),
            format!("Expected a value less than or equal to {}", js::number(max)),
        ));
    }
    check_exclusive(schema, value, path, issues);
    check_multiple(schema, value, path, issues);
}

fn check_exclusive(
    schema: &Map<String, Value>,
    value: f64,
    path: &mut [PathSegment],
    issues: &mut Vec<Issue>,
) {
    if let Some(min) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
        && matches!(
            value.partial_cmp(&min),
            None | Some(Ordering::Less | Ordering::Equal)
        )
    {
        issues.push(Issue::new(
            path.to_vec(),
            format!("Expected a value greater than {}", js::number(min)),
        ));
    }
    if let Some(max) = schema.get("exclusiveMaximum").and_then(Value::as_f64)
        && matches!(
            value.partial_cmp(&max),
            None | Some(Ordering::Greater | Ordering::Equal)
        )
    {
        issues.push(Issue::new(
            path.to_vec(),
            format!("Expected a value less than {}", js::number(max)),
        ));
    }
}

fn check_multiple(
    schema: &Map<String, Value>,
    value: f64,
    path: &mut [PathSegment],
    issues: &mut Vec<Issue>,
) {
    if let Some(step) = schema.get("multipleOf").and_then(Value::as_f64)
        && step != 0.0
        && (value / step).fract() != 0.0
    {
        issues.push(Issue::new(
            path.to_vec(),
            format!(
                "Expected a value that is a multiple of {}",
                js::number(step)
            ),
        ));
    }
}

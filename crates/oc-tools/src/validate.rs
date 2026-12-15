//! Input validation with Effect-compatible issue messages (`core/src/tool/runtime.ts`).
//!
//! Built-in tools are Effect schemas (`Flavor::Effect`); MCP/plugin tools carry raw JSON
//! Schema that Effect converts into a codec (`Flavor::Json`). Messages were captured from the
//! real runtime (`SchemaIssue.makeFormatterStandardSchemaV1`).

use serde_json::{Map, Value};

use crate::util::js;

mod checks;

use checks::{
    check_array, check_number, check_object, check_string, check_union, matches_base_type,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub path: Vec<PathSegment>,
    pub message: String,
}

impl Issue {
    pub fn new(path: Vec<PathSegment>, message: impl Into<String>) -> Self {
        Self {
            path,
            message: message.into(),
        }
    }

    /// Render the path like `formatInputIssues`.
    pub fn path_text(&self) -> String {
        let mut out = String::new();
        for segment in &self.path {
            match segment {
                PathSegment::Index(i) => out.push_str(&format!("[{i}]")),
                PathSegment::Key(k) => {
                    if out.is_empty() {
                        out.push_str(k);
                    } else {
                        out.push('.');
                        out.push_str(k);
                    }
                }
            }
        }
        if out.is_empty() { "root".into() } else { out }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// Effect `Schema` declared in code (built-in tools).
    Effect,
    /// Raw JSON Schema converted by `SchemaRepresentation.fromJsonSchemaDocument`.
    Json,
}

/// `formatInputIssues`.
pub fn format_input_issues(tool: &str, issues: &[Issue], value: &Value) -> String {
    let mut details: Vec<String> = issues
        .iter()
        .take(5)
        .map(|issue| format!("- {}: {}", issue.path_text(), issue.message))
        .collect();
    if issues.len() > 5 {
        details.push(format!(
            "- ...and {} more {}",
            issues.len() - 5,
            if issues.len() == 6 { "issue" } else { "issues" }
        ));
    }
    format!(
        "Invalid arguments for tool \"{tool}\":\n{}\n\nArguments provided:\n{}\n\nUpdate the arguments and call the tool again.",
        details.join("\n"),
        js::stringify_pretty(value)
    )
}

fn has_key(schema: &Value, key: &str) -> bool {
    match schema {
        Value::Object(map) => map.contains_key(key) || map.values().any(|v| has_key(v, key)),
        Value::Array(items) => items.iter().any(|v| has_key(v, key)),
        _ => false,
    }
}

/// Validate `value` against `schema`. For `Flavor::Json`, schemas containing `pattern`
/// fail codec construction upstream and are therefore not validated at all.
pub fn validate(schema: &Value, value: &Value, flavor: Flavor) -> Vec<Issue> {
    if flavor == Flavor::Json && has_key(schema, "pattern") {
        return Vec::new();
    }
    let mut issues = Vec::new();
    let root = schema;
    check(root, schema, value, &mut Vec::new(), flavor, &mut issues);
    issues
}

fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<(&'a Value, String)> {
    let rest = reference.strip_prefix("#/")?;
    let mut parts = rest.split('/');
    let container = parts.next()?;
    let name = parts.next()?;
    let target = root.get(container)?.get(name)?;
    Some((target, name.to_string()))
}

fn type_names(schema: &Value) -> Vec<String> {
    match schema.get("type") {
        Some(Value::String(t)) => vec![t.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

fn literal_text(value: &Value) -> String {
    match value {
        Value::String(s) => js::quote(s),
        Value::Number(n) => js::json_number(n),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Text describing what a schema expects (`Expected <describe>`).
fn describe(root: &Value, schema: &Value) -> String {
    if let Some(Value::String(reference)) = schema.get("$ref")
        && let Some((_, name)) = resolve_ref(root, reference)
    {
        return name;
    }
    if let Some(Value::Array(values)) = schema.get("enum") {
        return values
            .iter()
            .map(literal_text)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if let Some(value) = schema.get("const") {
        return literal_text(value);
    }
    if let Some(Value::Array(members)) = schema.get("anyOf").or_else(|| schema.get("oneOf")) {
        return members
            .iter()
            .map(|m| describe(root, m))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let names = type_names(schema);
    if !names.is_empty() {
        return names
            .iter()
            .map(|n| {
                if n == "integer" {
                    "number".to_string()
                } else {
                    n.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" | ");
    }
    "unknown".into()
}

fn matches_type(name: &str, value: &Value) -> bool {
    match name {
        "string" => value.is_string(),
        "number" | "integer" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn is_safe_integer(value: f64) -> bool {
    value.is_finite() && value.trunc() == value && value.abs() <= 9_007_199_254_740_991.0
}

fn check(
    root: &Value,
    schema: &Value,
    value: &Value,
    path: &mut Vec<PathSegment>,
    flavor: Flavor,
    issues: &mut Vec<Issue>,
) {
    let Some(map) = schema.as_object() else {
        return;
    };
    if let Some(Value::String(reference)) = map.get("$ref")
        && let Some((target, _)) = resolve_ref(root, reference)
    {
        let before = issues.len();
        let mut nested = Vec::new();
        check(root, target, value, path, flavor, &mut nested);
        // A failing type check on a referenced schema reports the reference name.
        if nested.len() == 1
            && nested[0].path == *path
            && nested[0].message.starts_with("Expected ")
            && !matches_base_type(target, value)
        {
            issues.push(Issue::new(
                path.clone(),
                format!("Expected {}", describe(root, schema)),
            ));
        } else {
            issues.extend(nested);
        }
        let _ = before;
        return;
    }
    if let Some(Value::Array(members)) = map.get("anyOf").or_else(|| map.get("oneOf")) {
        check_union(root, schema, members, value, path, flavor, issues);
        return;
    }
    // `Schema.Never` (an absent variant field, `optionalKey(Schema.Never)`): any present value fails.
    if map
        .get("not")
        .is_some_and(|n| n.as_object().is_some_and(Map::is_empty))
    {
        issues.push(Issue::new(path.clone(), "Expected never"));
        return;
    }
    if let Some(Value::Array(values)) = map.get("enum") {
        if !values.iter().any(|v| v == value) {
            issues.push(Issue::new(
                path.clone(),
                format!("Expected {}", describe(root, schema)),
            ));
        }
        return;
    }
    if let Some(constant) = map.get("const") {
        if constant != value {
            issues.push(Issue::new(
                path.clone(),
                format!("Expected {}", describe(root, schema)),
            ));
        }
        return;
    }
    let names = type_names(schema);
    if names.len() > 1 {
        if !names.iter().any(|n| matches_type(n, value)) {
            issues.push(Issue::new(
                path.clone(),
                format!("Expected {}", describe(root, schema)),
            ));
            return;
        }
    } else if let Some(name) = names.first()
        && !matches_type(name, value)
    {
        let expected = if name == "integer" {
            "number"
        } else {
            name.as_str()
        };
        issues.push(Issue::new(path.clone(), format!("Expected {expected}")));
        return;
    }
    match value {
        Value::Object(object) => check_object(root, map, object, path, flavor, issues),
        Value::Array(items) => check_array(root, map, items, path, flavor, issues),
        Value::String(text) => check_string(map, text, path, flavor, issues),
        Value::Number(number) => check_number(
            map,
            names.iter().any(|n| n == "integer"),
            number.as_f64().unwrap_or(f64::NAN),
            path,
            flavor,
            issues,
        ),
        _ => {}
    }
}

#[cfg(test)]
mod tests;

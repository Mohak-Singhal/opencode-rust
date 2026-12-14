//! String and number checks.

use serde_json::Value;

use super::{Issue, Seg, issue, js, literal, mismatch};

pub(super) fn check_string(
    schema: &Value,
    name: Option<&str>,
    v: &Value,
    path: &mut Vec<Seg>,
) -> Result<(), Issue> {
    let Some(s) = v.as_str() else {
        return Err(mismatch(path, schema, name));
    };
    if name == Some("Generate.ImageAspect") {
        // `TemplateLiteral([Number, ":", Number])` (the document's pattern), then its `isPattern` check.
        let template = schema
            .get("pattern")
            .and_then(Value::as_str)
            .and_then(|p| oc_util::regex_cache::get(p).ok());
        if template.is_some_and(|re| !re.is_match(s)) {
            return Err(issue(
                path,
                "Expected a string matching template literal parts".into(),
            ));
        }
        let strict = r"^\d+(?:\.\d+)?:\d+(?:\.\d+)?$";
        if !oc_util::regex_cache::get(strict).is_ok_and(|re| re.is_match(s)) {
            return Err(issue(
                path,
                format!("Expected a string matching the RegExp {strict}"),
            ));
        }
        return Ok(());
    }
    if let Some(p) = schema.get("pattern").and_then(Value::as_str) {
        if let Some(prefix) = starts_with_prefix(p) {
            if !s.starts_with(&prefix) {
                return Err(issue(
                    path,
                    format!(
                        "Expected a string starting with {}",
                        js(&Value::String(prefix))
                    ),
                ));
            }
        } else if let Ok(re) = oc_util::regex_cache::get(p)
            && !re.is_match(s)
        {
            return Err(issue(
                path,
                format!("Expected a string matching the RegExp {p}"),
            ));
        }
    }
    let len = s.encode_utf16().count() as u64;
    if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
        && len < min
    {
        return Err(issue(
            path,
            format!("Expected a value with a length of at least {min}"),
        ));
    }
    if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
        && len > max
    {
        return Err(issue(
            path,
            format!("Expected a value with a length of at most {max}"),
        ));
    }
    Ok(())
}

pub(super) fn check_number(
    t: &str,
    schema: &Value,
    name: Option<&str>,
    v: &Value,
    path: &mut Vec<Seg>,
) -> Result<(), Issue> {
    let Some(n) = v.as_f64() else {
        return Err(mismatch(path, schema, name));
    };
    if t == "integer" && n.fract() != 0.0 {
        return Err(issue(path, "Expected an integer".into()));
    }
    let fmt = crate::support::js_number_string;
    if let Some(m) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
        && n <= m
    {
        return Err(issue(
            path,
            format!("Expected a value greater than {}", fmt(m)),
        ));
    }
    // A plugin schema's bounded range is one `isBetween` check (the OpenAPI document's pairs are
    // separate checks, such as an Int's safe range).
    if BETWEEN.get()
        && let (Some(min), Some(max)) = (
            schema.get("minimum").and_then(Value::as_f64),
            schema.get("maximum").and_then(Value::as_f64),
        )
        && !(n >= min && n <= max)
    {
        return Err(issue(
            path,
            format!("Expected a value between {} and {}", fmt(min), fmt(max)),
        ));
    }
    if let Some(m) = schema.get("minimum").and_then(Value::as_f64)
        && n < m
    {
        return Err(issue(
            path,
            format!("Expected a value greater than or equal to {}", fmt(m)),
        ));
    }
    if let Some(m) = schema.get("exclusiveMaximum").and_then(Value::as_f64)
        && n >= m
    {
        return Err(issue(
            path,
            format!("Expected a value less than {}", fmt(m)),
        ));
    }
    if let Some(m) = schema.get("maximum").and_then(Value::as_f64)
        && n > m
    {
        return Err(issue(
            path,
            format!("Expected a value less than or equal to {}", fmt(m)),
        ));
    }
    Ok(())
}

/// `Schema.isStartingWith` exports `^<escaped prefix>`: recover the prefix when the pattern is exactly that.
pub(super) fn starts_with_prefix(pattern: &str) -> Option<String> {
    let rest = pattern.strip_prefix('^')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?),
            '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' => {
                return None;
            }
            c => out.push(c),
        }
    }
    Some(out)
}

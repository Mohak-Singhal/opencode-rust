//! Common form semantics. Callers retain their own presentation and missing-value handling.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

#[derive(Clone, Copy)]
pub enum Profile {
    /// Integration method forms use array-valued options.
    Integration,
    /// Server-side interactive forms.
    Interactive,
    /// Terminal form messages and bounds.
    Terminal,
    /// CLI text entry has integer-valued length bounds and skips optional empty values.
    Cli,
}

#[derive(Debug, PartialEq)]
pub enum TextIssue {
    TooShort(f64),
    TooLong(f64),
    PatternMismatch,
    InvalidPattern,
    Email,
    Uri,
    Date,
    DateTime,
}

#[derive(Debug, PartialEq)]
pub enum NumberIssue {
    NotFinite,
    NotInteger,
    TooSmall(f64),
    TooLarge(f64),
}

static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@]+$").expect("email regex"));
static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("date regex"));

pub fn valid_date(value: &str) -> bool {
    DATE.is_match(value) && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

fn valid_date_time(value: &str) -> bool {
    crate::js_date::parse(value).is_some()
}

/// Checks string constraints in the same order as the form clients and services. JavaScript
/// strings use UTF-16 code units, including in the terminal's minLength/maxLength checks.
pub fn text_issue(field: &Value, text: &str, profile: Profile) -> Option<TextIssue> {
    let bound = |key: &str| {
        if matches!(profile, Profile::Cli) {
            field.get(key).and_then(Value::as_u64).map(|n| n as f64)
        } else {
            field.get(key).and_then(Value::as_f64)
        }
    };
    let length = text.encode_utf16().count() as f64;
    if let Some(min) = bound("minLength")
        && length < min
    {
        return Some(TextIssue::TooShort(min));
    }
    if let Some(max) = bound("maxLength")
        && length > max
    {
        return Some(TextIssue::TooLong(max));
    }
    if let Some(pattern) = field.get("pattern").and_then(Value::as_str) {
        match crate::regex_cache::get(pattern) {
            Ok(re) if !re.is_match(text) => return Some(TextIssue::PatternMismatch),
            Err(_) => return Some(TextIssue::InvalidPattern),
            _ => {}
        }
    }
    match field.get("format").and_then(Value::as_str) {
        Some("email") if !EMAIL.is_match(text) => Some(TextIssue::Email),
        Some("uri") if url::Url::parse(text).is_err() => Some(TextIssue::Uri),
        Some("date") if !valid_date(text) => Some(TextIssue::Date),
        Some("date-time") if !valid_date_time(text) => Some(TextIssue::DateTime),
        _ => None,
    }
}

pub fn number_issue(field: &Value, value: f64) -> Option<NumberIssue> {
    if !value.is_finite() {
        return Some(NumberIssue::NotFinite);
    }
    if field.get("type").and_then(Value::as_str) == Some("integer") && value.fract() != 0.0 {
        return Some(NumberIssue::NotInteger);
    }
    if let Some(min) = field.get("minimum").and_then(Value::as_f64)
        && value < min
    {
        return Some(NumberIssue::TooSmall(min));
    }
    if let Some(max) = field.get("maximum").and_then(Value::as_f64)
        && value > max
    {
        return Some(NumberIssue::TooLarge(max));
    }
    None
}

fn string<'a>(field: &'a Value, key: &str) -> &'a str {
    field.get(key).and_then(Value::as_str).unwrap_or("")
}

fn yes(field: &Value, key: &str) -> bool {
    field.get(key).and_then(Value::as_bool) == Some(true)
}

fn option_exists(field: &Value, value: &str) -> bool {
    field
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("value").and_then(Value::as_str) == Some(value))
        })
}

/// Service-level field checks shared by integration and interactive forms. Activity, unknown
/// fields and external acknowledgements are checked by the owning service before this call.
pub fn field_issue(field: &Value, value: &Value, profile: Profile) -> Option<String> {
    let key = string(field, "key");
    let required = yes(field, "required");
    match string(field, "type") {
        "string" => {
            let Some(text) = value.as_str() else {
                return Some(format!("Expected string for form field: {key}"));
            };
            if required && text.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if let Some(issue) = text_issue(field, text, profile) {
                let message = match issue {
                    TextIssue::TooShort(_) => "Form field is too short",
                    TextIssue::TooLong(_) => "Form field is too long",
                    TextIssue::PatternMismatch => "Form field does not match pattern",
                    TextIssue::InvalidPattern => "Form field has invalid pattern",
                    TextIssue::Email => "Expected email for form field",
                    TextIssue::Uri => "Expected URI for form field",
                    TextIssue::Date => "Expected date for form field",
                    TextIssue::DateTime => "Expected date-time for form field",
                };
                return Some(format!("{message}: {key}"));
            }
            let has_options = if matches!(profile, Profile::Integration) {
                field.get("options").is_some_and(Value::is_array)
            } else {
                field.get("options").is_some()
            };
            if has_options && !yes(field, "custom") && !option_exists(field, text) {
                return Some(format!("Invalid option for form field: {key}"));
            }
            None
        }
        "number" | "integer" => {
            let Some(number) = value.as_f64() else {
                return Some(format!("Expected number for form field: {key}"));
            };
            number_issue(field, number).map(|issue| {
                let message = match issue {
                    NumberIssue::NotFinite => "Expected number for form field",
                    NumberIssue::NotInteger => "Expected integer for form field",
                    NumberIssue::TooSmall(_) => "Form field is too small",
                    NumberIssue::TooLarge(_) => "Form field is too large",
                };
                format!("{message}: {key}")
            })
        }
        "boolean" => {
            (!value.is_boolean()).then(|| format!("Expected boolean for form field: {key}"))
        }
        "multiselect" => {
            let Some(items) = value
                .as_array()
                .filter(|items| items.iter().all(Value::is_string))
            else {
                return Some(format!("Expected string array for form field: {key}"));
            };
            if required && items.is_empty() {
                return Some(format!("Missing required form field: {key}"));
            }
            if field
                .get("minItems")
                .and_then(Value::as_f64)
                .is_some_and(|min| (items.len() as f64) < min)
            {
                return Some(format!("Too few selections for form field: {key}"));
            }
            if field
                .get("maxItems")
                .and_then(Value::as_f64)
                .is_some_and(|max| (items.len() as f64) > max)
            {
                return Some(format!("Too many selections for form field: {key}"));
            }
            if !yes(field, "custom")
                && items.iter().any(|item| {
                    !option_exists(
                        field,
                        item.as_str().expect("all items were checked to be strings"),
                    )
                })
            {
                return Some(format!("Invalid option for form field: {key}"));
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn javascript_lengths_and_urls_match_upstream_forms() {
        assert_eq!(
            text_issue(&json!({"minLength":2}), "😀", Profile::Terminal),
            None
        );
        assert_eq!(
            text_issue(&json!({"maxLength":1}), "😀", Profile::Terminal),
            Some(TextIssue::TooLong(1.0))
        );
        assert_eq!(
            text_issue(
                &json!({"format":"uri"}),
                "mailto:person@example.com",
                Profile::Terminal
            ),
            None
        );
        assert_eq!(
            text_issue(&json!({"format":"uri"}), "relative/path", Profile::Terminal),
            Some(TextIssue::Uri)
        );
    }

    #[test]
    fn preserves_option_profiles_date_parsing_and_error_order() {
        let field = json!({"key":"when","type":"string","format":"date-time"});
        assert_eq!(
            field_issue(&field, &json!("2026-12-06"), Profile::Integration),
            None
        );
        assert_eq!(
            field_issue(&field, &json!("2026-12-06"), Profile::Interactive),
            None
        );
        assert_eq!(
            field_issue(&field, &json!("not a date"), Profile::Interactive),
            Some("Expected date-time for form field: when".into())
        );
        assert_eq!(
            field_issue(
                &json!({"key":"x","type":"string","minLength":2,"pattern":"["}),
                &json!("x"),
                Profile::Interactive
            ),
            Some("Form field is too short: x".into())
        );
        assert_eq!(
            field_issue(
                &json!({"key":"x","type":"string","pattern":"["}),
                &json!("x"),
                Profile::Interactive
            ),
            Some("Form field has invalid pattern: x".into())
        );
    }

    #[test]
    fn checks_strict_dates_and_numeric_bounds() {
        assert!(valid_date("2024-02-29"));
        assert!(!valid_date("2025-02-29"));
        assert!(!valid_date("2026-1-01"));
        assert_eq!(
            number_issue(&json!({"type":"integer","minimum":2}), 1.5),
            Some(NumberIssue::NotInteger)
        );
        assert_eq!(
            number_issue(&json!({"minimum":2}), 1.0),
            Some(NumberIssue::TooSmall(2.0))
        );
    }
}

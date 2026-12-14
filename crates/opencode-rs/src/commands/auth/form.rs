//! Answering an integration's input form (`form.ts`): field visibility, validation and the
//! prompts or `--input` values for each field.

use serde_json::{Map, Value};

use super::{Flow, arr, require_interactive, s};
use crate::ui;

fn active(field: &Value, answer: &Map<String, Value>) -> bool {
    if s(field, "type") == "external" {
        return true;
    }
    let Some(when) = field.get("when").and_then(Value::as_array) else {
        return true;
    };
    when.iter().all(|c| {
        let Some(value) = answer.get(s(c, "key")) else {
            return false;
        };
        let expected = c.get("value").cloned().unwrap_or(Value::Null);
        let matches = match value {
            Value::Array(items) => {
                let text = match &expected {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                items.iter().any(|i| i.as_str() == Some(text.as_str()))
            }
            v => *v == expected,
        };
        if s(c, "op") == "eq" {
            matches
        } else {
            !matches
        }
    })
}

pub(super) fn validate_text(field: &Value, value: &str) -> Option<String> {
    let required = field
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if value.is_empty() {
        return required.then(|| "Required".into());
    }
    let ty = s(field, "type");
    if ty == "number" || ty == "integer" {
        let Ok(n) = value.trim().parse::<f64>() else {
            return Some("Expected a number".into());
        };
        use oc_util::form_validation::{NumberIssue, number_issue};
        return number_issue(field, n).map(|issue| match issue {
            NumberIssue::NotFinite => "Expected a number".into(),
            NumberIssue::NotInteger => "Expected an integer".into(),
            NumberIssue::TooSmall(_) => format!("Must be at least {}", field["minimum"]),
            NumberIssue::TooLarge(_) => format!("Must be at most {}", field["maximum"]),
        });
    }
    use oc_util::form_validation::{Profile, TextIssue, text_issue};
    text_issue(field, value, Profile::Cli).map(|issue| match issue {
        TextIssue::TooShort(_) => format!(
            "Must be at least {} characters",
            field["minLength"].as_u64().unwrap()
        ),
        TextIssue::TooLong(_) => format!(
            "Must be at most {} characters",
            field["maxLength"].as_u64().unwrap()
        ),
        TextIssue::PatternMismatch | TextIssue::InvalidPattern => "Invalid format".into(),
        TextIssue::Email => "Expected an email address".into(),
        TextIssue::Uri => "Expected a URL".into(),
        TextIssue::Date => "Expected a date".into(),
        TextIssue::DateTime => "Expected a date and time".into(),
    })
}

/// `formValidateValue` (subset: required/type checks of supplied answers).
fn validate_value(field: &Value, value: Option<&Value>) -> Option<String> {
    let required = field
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match value {
        None => required.then(|| "Required".into()),
        Some(Value::String(v)) => validate_text(field, v),
        Some(Value::Number(n)) => validate_text(field, &n.to_string()),
        _ => None,
    }
}

/// What a picker resolved with nothing matching stands for (upstream passes `undefined` on).
pub(super) const UNDEFINED: &str = "undefined";

/// Stand-ins for the `custom` / `skip` symbols upstream's form pickers add to their options.
const CUSTOM: &str = "\u{0}custom";
const SKIP: &str = "\u{0}skip";

fn answer_field(field: &Value) -> Result<Option<Value>, Flow> {
    require_interactive("Authentication form input requires an interactive terminal")?;
    let key = s(field, "key");
    let message = field
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(key)
        .to_string();
    if let Some(d) = field.get("description").and_then(Value::as_str) {
        ui::log::info(d);
    }
    let required = field
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ty = s(field, "type");
    match ty {
        "external" => {
            let url = s(field, "url");
            ui::log::info(url);
            ui::open_url(url);
            let msg = if message.is_empty() {
                "Continue after completing this step?".to_string()
            } else {
                message.clone()
            };
            if !ui::confirm(&msg, true)? {
                return Err(Flow::Error(anyhow::anyhow!(
                    "{} is required",
                    if message.is_empty() {
                        "External step"
                    } else {
                        &message
                    }
                )));
            }
            Ok(Some(Value::Bool(true)))
        }
        "boolean" => {
            if required {
                return Ok(Some(Value::Bool(ui::confirm(
                    &message,
                    field
                        .get("default")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                )?)));
            }
            let choices =
                [("true", "Yes"), ("false", "No"), ("skip", "Skip")].map(|(v, l)| ui::Choice {
                    value: v.into(),
                    label: l.into(),
                    hint: None,
                });
            let initial = match field.get("default").and_then(Value::as_bool) {
                Some(true) => "true",
                Some(false) => "false",
                None => "skip",
            };
            Ok(
                match ui::select(&message, &choices, Some(initial))?.as_str() {
                    "true" => Some(Value::Bool(true)),
                    "false" => Some(Value::Bool(false)),
                    _ => None,
                },
            )
        }
        "multiselect" => {
            let mut choices: Vec<ui::Choice> = arr(field, "options")
                .iter()
                .map(|o| ui::Choice {
                    value: s(o, "value").into(),
                    label: s(o, "label").into(),
                    hint: o
                        .get("description")
                        .and_then(Value::as_str)
                        .map(String::from),
                })
                .collect();
            if field
                .get("custom")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                choices.push(ui::Choice {
                    value: CUSTOM.into(),
                    label: "Type another value".into(),
                    hint: None,
                });
            }
            let initial: Vec<String> = arr(field, "default")
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            let min_items = field.get("minItems").and_then(Value::as_u64).unwrap_or(0);
            let values = ui::multiselect(&message, &choices, &initial, required || min_items > 0)?;
            let mut selected: Vec<Value> = values
                .iter()
                .filter(|v| *v != CUSTOM)
                .map(|v| Value::String(v.clone()))
                .collect();
            if values.iter().any(|v| v == CUSTOM) {
                selected.push(Value::String(ui::text(
                    "Enter value",
                    ui::TextOptions::default(),
                    &ui::required,
                )?));
            }
            if let Some(min) = field.get("minItems").and_then(Value::as_u64)
                && (selected.len() as u64) < min
            {
                return Err(Flow::Error(anyhow::anyhow!("Select at least {min}")));
            }
            if let Some(max) = field.get("maxItems").and_then(Value::as_u64)
                && (selected.len() as u64) > max
            {
                return Err(Flow::Error(anyhow::anyhow!("Select at most {max}")));
            }
            Ok(Some(Value::Array(selected)))
        }
        _ => {
            if ty == "string"
                && let Some(options) = field.get("options").and_then(Value::as_array)
            {
                let mut choices: Vec<ui::Choice> = options
                    .iter()
                    .map(|o| ui::Choice {
                        value: s(o, "value").into(),
                        label: s(o, "label").into(),
                        hint: o
                            .get("description")
                            .and_then(Value::as_str)
                            .map(String::from),
                    })
                    .collect();
                if field
                    .get("custom")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    choices.push(ui::Choice {
                        value: CUSTOM.into(),
                        label: "Type your own answer".into(),
                        hint: None,
                    });
                }
                if !required {
                    choices.push(ui::Choice {
                        value: SKIP.into(),
                        label: "Skip".into(),
                        hint: None,
                    });
                }
                let v = ui::select(
                    &message,
                    &choices,
                    field.get("default").and_then(Value::as_str),
                )?;
                if v == SKIP {
                    return Ok(None);
                }
                if v != CUSTOM {
                    return Ok(Some(Value::String(v)));
                }
            }
            let f = field.clone();
            let default = match field.get("default") {
                None | Some(Value::Null) => None,
                Some(Value::String(v)) => Some(v.clone()),
                Some(v) => Some(v.to_string()),
            };
            let opts = ui::TextOptions {
                placeholder: if ty == "string" {
                    field.get("placeholder").and_then(Value::as_str)
                } else {
                    None
                },
                initial_value: default.as_deref(),
            };
            let value = ui::text(&message, opts, &|v| validate_text(&f, v.unwrap_or("")))?;
            if value.is_empty() && !required {
                return Ok(None);
            }
            if ty == "string" {
                return Ok(Some(Value::String(value)));
            }
            Ok(Some(
                value
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            ))
        }
    }
}

/// `answerForm(fields, --answer items)`
pub fn answer_form(fields: Option<&Value>, input: &[String]) -> Result<Option<Value>, Flow> {
    let fields = fields.and_then(Value::as_array);
    let mut supplied = indexmap::IndexMap::new();
    for item in input {
        let sep = item
            .find('=')
            .filter(|i| *i >= 1)
            .ok_or_else(|| anyhow::anyhow!("Expected --answer key=value"))?;
        let key = &item[..sep];
        if !fields.is_some_and(|f| f.iter().any(|x| s(x, "key") == key)) {
            return Err(Flow::Error(anyhow::anyhow!("Unknown form field: {key}")));
        }
        supplied.insert(key.to_string(), item[sep + 1..].to_string());
    }
    let Some(fields) = fields else {
        return Ok(None);
    };
    let mut answer = Map::new();
    for field in fields {
        let key = s(field, "key").to_string();
        if !active(field, &answer) {
            if supplied.contains_key(&key) {
                return Err(Flow::Error(anyhow::anyhow!(
                    "Form field is not active: {key}"
                )));
            }
            continue;
        }
        let ty = s(field, "type");
        let value = match supplied.get(&key) {
            Some(raw) => {
                if ty == "external" {
                    return Err(Flow::Error(anyhow::anyhow!(
                        "External form field requires interactive confirmation: {key}"
                    )));
                }
                if ty == "string" {
                    Some(Value::String(raw.clone()))
                } else {
                    Some(serde_json::from_str::<Value>(raw).map_err(|_| {
                        anyhow::anyhow!("Expected a JSON value for form field: {key}")
                    })?)
                }
            }
            None if ty != "external"
                && field
                    .get("hidden")
                    .and_then(Value::as_bool)
                    .unwrap_or(false) =>
            {
                field.get("default").cloned()
            }
            None => answer_field(field)?,
        };
        if ty != "external"
            && let Some(invalid) = validate_value(field, value.as_ref())
        {
            return Err(Flow::Error(anyhow::anyhow!("{key}: {invalid}")));
        }
        if let Some(v) = value {
            answer.insert(key, v);
        }
    }
    Ok(Some(Value::Object(answer)))
}

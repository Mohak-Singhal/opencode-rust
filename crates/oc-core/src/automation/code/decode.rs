//! Decoding a program's return value as Effect's schema words it.

use super::*;

/// The issue of `Schema.decodeUnknownResult(Schema.NullOr(CodeResult), { onExcessProperty: "error" })`, first one
/// only, as Effect words it.
fn issue(message: &str, path: &[&str]) -> String {
    if path.is_empty() {
        return message.to_string();
    }
    let at: String = path
        .iter()
        .map(|k| format!("[{}]", Value::from(*k)))
        .collect();
    format!("{message}\n  at {at}")
}

fn has_non_space(text: &str) -> bool {
    text.encode_utf16()
        .any(|c| !oc_codemode::number::is_js_whitespace(c))
}

/// A struct's fields: the first excess property (in input order), else `None`.
fn excess<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    map.keys()
        .find(|k| !keys.contains(&k.as_str()))
        .map(String::as_str)
}

/// A non-blank string field (`Schema.String.check(Schema.isPattern(/\S/))`).
fn non_blank(map: &Map<String, Value>, key: &str, path: &[&str]) -> Result<String, String> {
    let at: Vec<&str> = path.iter().copied().chain(std::iter::once(key)).collect();
    match map.get(key) {
        None => Err(issue("Missing key", &at)),
        Some(Value::String(s)) if has_non_space(s) => Ok(s.clone()),
        Some(Value::String(_)) => Err(issue("Expected a string matching the RegExp \\S", &at)),
        Some(_) => Err(issue("Expected string", &at)),
    }
}

/// `Automation.decodeCodeResult`: the state (if returned), `done` and the send.
pub fn decode_result(value: &Value) -> Result<(Option<Value>, bool, Option<Send>), String> {
    let map = match value {
        Value::Null => return Ok((None, false, None)),
        Value::Object(map) => map,
        _ => return Err(issue("Expected Automation.CodeResult | null", &[])),
    };
    if let Some(key) = excess(map, &["state", "done", "send"]) {
        return Err(issue("Expected no excess property", &[key]));
    }
    let done = match map.get("done") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(issue("Expected boolean", &["done"])),
    };
    let send = match map.get("send") {
        None => None,
        Some(Value::Object(send)) => {
            if let Some(key) = excess(send, &["prompt", "to"]) {
                return Err(issue("Expected no excess property", &["send", key]));
            }
            let prompt = non_blank(send, "prompt", &["send"])?;
            let (subagent, model) = match send.get("to") {
                None => (None, None),
                Some(Value::Object(to)) => {
                    if let Some(key) = excess(to, &["subagent", "model"]) {
                        return Err(issue("Expected no excess property", &["send", "to", key]));
                    }
                    let subagent = Some(non_blank(to, "subagent", &["send", "to"])?);
                    let model = if to.contains_key("model") {
                        Some(non_blank(to, "model", &["send", "to"])?)
                    } else {
                        None
                    };
                    (subagent, model)
                }
                Some(_) => return Err(issue("Expected object", &["send", "to"])),
            };
            Some(Send {
                prompt,
                subagent,
                model,
            })
        }
        Some(_) => return Err(issue("Expected object", &["send"])),
    };
    Ok((map.get("state").cloned(), done, send))
}

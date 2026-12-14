//! Decoding of the Anthropic provider options (`thinking`, `cache_control`, `output_config`, context management).

use super::options_error;
use crate::error::AIError;
use crate::json::{Object, num};
use serde_json::{Value, json};

fn decode_block_binding(value: Option<&Value>) -> Result<Option<Value>, AIError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(o)) => {
            let mut out = Object::new();
            match o.get("prefix_mismatch_behavior") {
                None => {}
                Some(Value::String(s)) => {
                    out.insert("prefix_mismatch_behavior".into(), Value::String(s.clone()));
                }
                Some(_) => return Err(options_error("thinking")),
            }
            Ok(Some(Value::Object(out)))
        }
        Some(_) => Err(options_error("thinking")),
    }
}

fn opt_string(o: &Object, key: &str, field: &str) -> Result<Option<Value>, AIError> {
    match o.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(Value::String(s.clone()))),
        Some(_) => Err(options_error(field)),
    }
}

/// Decode `thinking` into its wire form (ordered).
pub fn decode_thinking(value: &Value) -> Result<Object, AIError> {
    let o = value.as_object().ok_or_else(|| options_error("thinking"))?;
    let kind = o
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| options_error("thinking"))?;
    let mut out = Object::new();
    match kind {
        "enabled" => {
            let budget = o
                .get("budgetTokens")
                .filter(|v| v.is_number())
                .or_else(|| o.get("budget_tokens").filter(|v| v.is_number()))
                .ok_or_else(|| options_error("thinking"))?;
            out.insert("type".into(), json!("enabled"));
            out.insert("budget_tokens".into(), budget.clone());
            if let Some(d) = opt_string(o, "display", "thinking")? {
                out.insert("display".into(), d);
            }
            if let Some(b) = decode_block_binding(o.get("block_binding"))? {
                out.insert("block_binding".into(), b);
            }
        }
        "adaptive" => {
            out.insert("type".into(), json!("adaptive"));
            if let Some(d) = opt_string(o, "display", "thinking")? {
                out.insert("display".into(), d);
            }
            if let Some(b) = decode_block_binding(o.get("block_binding"))? {
                out.insert("block_binding".into(), b);
            }
        }
        "disabled" | "between_tools" => {
            out.insert("type".into(), json!(kind));
        }
        _ => return Err(options_error("thinking")),
    }
    Ok(out)
}

pub(super) fn is_thinking_off(value: Option<&Value>) -> bool {
    value
        .and_then(|v| v.as_object())
        .map(|o| {
            matches!(
                o.get("type").and_then(Value::as_str),
                Some("disabled" | "between_tools")
            ) && !o.is_empty()
        })
        .unwrap_or(false)
}

fn decode_cache_control(value: &Value, field: &str) -> Result<Value, AIError> {
    let o = value.as_object().ok_or_else(|| options_error(field))?;
    if o.get("type").and_then(Value::as_str) != Some("ephemeral") {
        return Err(options_error(field));
    }
    let mut out = Object::new();
    out.insert("type".into(), json!("ephemeral"));
    match o.get("ttl") {
        None => {}
        Some(Value::String(t)) if crate::types::is_cache_ttl(t) => {
            out.insert("ttl".into(), Value::String(t.clone()));
        }
        Some(_) => return Err(options_error(field)),
    }
    Ok(Value::Object(out))
}

fn decode_output_config(
    value: &Value,
    field: &str,
) -> Result<(Option<String>, Option<Value>), AIError> {
    let o = value.as_object().ok_or_else(|| options_error(field))?;
    let effort = match o.get("effort") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return Err(options_error(field)),
    };
    let format = match o.get("format") {
        None | Some(Value::Null) => None,
        Some(Value::Object(f)) => {
            if f.get("type").and_then(Value::as_str) != Some("json_schema")
                || !f.get("schema").map(Value::is_object).unwrap_or(false)
            {
                return Err(options_error(field));
            }
            Some(json!({"type": "json_schema", "schema": f["schema"].clone()}))
        }
        Some(_) => return Err(options_error(field)),
    };
    Ok((effort, format))
}

#[derive(Debug, Default, Clone)]
pub(super) struct Options {
    pub(super) context_management: Option<Value>,
    pub(super) thinking: Option<Object>,
    pub(super) effort: Option<String>,
    pub(super) service_tier: Option<Value>,
    pub(super) speed: Option<Value>,
    pub(super) metadata: Option<Value>,
    pub(super) container: Option<Value>,
    pub(super) inference_geo: Option<Value>,
    pub(super) cache_control: Option<Value>,
    pub(super) output_effort: Option<String>,
    pub(super) output_format: Option<Value>,
}

fn decode_context_management(value: &Value) -> Result<Value, AIError> {
    let err = || options_error("contextManagement");
    let edits = value
        .get("edits")
        .and_then(Value::as_array)
        .ok_or_else(err)?;
    let mut out = vec![];
    for edit in edits {
        let e = edit.as_object().ok_or_else(err)?;
        if e.get("type").and_then(Value::as_str) != Some("compact_20260112") {
            return Err(err());
        }
        let mut item = Object::new();
        item.insert("type".into(), json!("compact_20260112"));
        if let Some(trigger) = e.get("trigger") {
            let t = trigger.as_object().ok_or_else(err)?;
            let value = t.get("value").and_then(Value::as_f64).ok_or_else(err)?;
            if t.get("type").and_then(Value::as_str) != Some("input_tokens")
                || value.fract() != 0.0
                || value < 50000.0
            {
                return Err(err());
            }
            item.insert(
                "trigger".into(),
                json!({"type": "input_tokens", "value": num(value)}),
            );
        }
        if let Some(p) = e.get("pauseAfterCompaction") {
            if !p.is_boolean() {
                return Err(err());
            }
            item.insert("pause_after_compaction".into(), p.clone());
        }
        if let Some(i) = e.get("instructions") {
            if !i.is_string() {
                return Err(err());
            }
            item.insert("instructions".into(), i.clone());
        }
        out.push(Value::Object(item));
    }
    Ok(json!({ "edits": out }))
}

pub(super) fn decode_options(po: Option<&Object>) -> Result<Options, AIError> {
    let mut out = Options::default();
    let Some(po) = po else { return Ok(out) };
    let get = |k: &str| po.get(k).filter(|v| !v.is_null());
    if let Some(v) = get("contextManagement") {
        out.context_management = Some(decode_context_management(v)?);
    }
    if let Some(v) = get("thinking") {
        out.thinking = Some(decode_thinking(v)?);
    }
    if let Some(v) = get("effort") {
        out.effort = Some(
            v.as_str()
                .ok_or_else(|| options_error("effort"))?
                .to_string(),
        );
    }
    for key in ["service_tier", "serviceTier"] {
        if let Some(v) = get(key)
            && !v.is_string()
        {
            return Err(options_error(key));
        }
    }
    out.service_tier = get("service_tier").or_else(|| get("serviceTier")).cloned();
    // Fast mode: `"fast" | "standard"`, any string passes.
    if let Some(v) = get("speed") {
        if !v.is_string() {
            return Err(options_error("speed"));
        }
        out.speed = Some(v.clone());
    }
    if let Some(v) = get("metadata") {
        let o = v.as_object().ok_or_else(|| options_error("metadata"))?;
        let mut m = Object::new();
        if let Some(u) = o.get("user_id") {
            if !(u.is_string() || u.is_null()) {
                return Err(options_error("metadata"));
            }
            m.insert("user_id".into(), u.clone());
        }
        out.metadata = Some(Value::Object(m));
    }
    if let Some(v) = get("container") {
        match v {
            Value::String(_) => out.container = Some(v.clone()),
            Value::Object(o) => {
                let mut c = Object::new();
                if let Some(id) = o.get("id") {
                    c.insert("id".into(), id.clone());
                }
                if let Some(skills) = o.get("skills") {
                    c.insert("skills".into(), skills.clone());
                }
                out.container = Some(Value::Object(c));
            }
            _ => return Err(options_error("container")),
        }
    }
    out.inference_geo = get("inference_geo")
        .or_else(|| get("inferenceGeo"))
        .cloned();
    let cc = get("cache_control")
        .map(|v| decode_cache_control(v, "cache_control"))
        .transpose()?;
    let cc2 = get("cacheControl")
        .map(|v| decode_cache_control(v, "cacheControl"))
        .transpose()?;
    out.cache_control = cc.or(cc2);
    let oc = get("output_config")
        .map(|v| decode_output_config(v, "output_config"))
        .transpose()?;
    let oc2 = get("outputConfig")
        .map(|v| decode_output_config(v, "outputConfig"))
        .transpose()?;
    if let Some((effort, format)) = oc.or(oc2) {
        out.output_effort = effort;
        out.output_format = format;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Lowering
// ---------------------------------------------------------------------------------------------

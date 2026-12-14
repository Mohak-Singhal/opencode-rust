//! Whole-object Effect Schema decode of `TuiConfigV1.Info` and its field decoders.

use indexmap::IndexMap;
use serde_json::{Map, Number, Value};

use super::{
    ATTENTION_SOUND_NAMES, PluginSpec, ScrollAcceleration, TuiConfigV1, decode_v1_overrides,
};

/// Decode `TuiConfigV1.Info`. Returns `None` when the input is not an object or any declared
/// field is invalid.
pub fn decode_tui_v1(input: &Value) -> Option<TuiConfigV1> {
    let o = input.as_object()?;
    let mut out = TuiConfigV1::default();
    if let Some(v) = o.get("$schema") {
        out.schema = Some(v.as_str()?.to_string());
    }
    if let Some(v) = o.get("theme") {
        out.theme = Some(v.as_str()?.to_string());
    }
    if let Some(v) = o.get("keybinds") {
        out.keybinds = Some(decode_v1_overrides(v)?);
    }
    if let Some(v) = o.get("plugin") {
        out.plugin = Some(
            v.as_array()?
                .iter()
                .map(decode_plugin_spec)
                .collect::<Option<Vec<_>>>()?,
        );
    }
    if let Some(v) = o.get("plugin_enabled") {
        let mut map = IndexMap::new();
        for (k, b) in v.as_object()? {
            map.insert(k.clone(), b.as_bool()?);
        }
        out.plugin_enabled = Some(map);
    }
    if let Some(v) = o.get("leader_timeout") {
        out.leader_timeout = Some(positive_int(v)?);
    }
    if let Some(v) = o.get("attention") {
        out.attention = Some(decode_attention(v)?);
    }
    if let Some(v) = o.get("prompt") {
        out.prompt = Some(decode_prompt(v)?);
    }
    if let Some(v) = o.get("scroll_speed") {
        let n = number(v)?;
        if n.as_f64()? < 0.001 {
            return None;
        }
        out.scroll_speed = Some(n);
    }
    if let Some(v) = o.get("scroll_acceleration") {
        let enabled = v.as_object()?.get("enabled")?.as_bool()?;
        out.scroll_acceleration = Some(ScrollAcceleration { enabled });
    }
    if let Some(v) = o.get("diff_style") {
        match v.as_str() {
            Some(s @ ("auto" | "stacked")) => out.diff_style = Some(s.to_string()),
            _ => return None,
        }
    }
    if let Some(v) = o.get("mouse") {
        out.mouse = Some(v.as_bool()?);
    }
    if let Some(v) = o.get("cursor") {
        out.cursor = Some(decode_cursor(v)?);
    }
    Some(out)
}

fn decode_plugin_spec(value: &Value) -> Option<PluginSpec> {
    match value {
        Value::String(s) => Some(PluginSpec::Name(s.clone())),
        Value::Array(items) if items.len() == 2 => {
            let name = items[0].as_str()?.to_string();
            let options = items[1].as_object()?.clone();
            Some(PluginSpec::Tuple(name, options))
        }
        _ => None,
    }
}

/// JSON number with integral floats normalized to integers (JavaScript prints `2000.0` as `2000`).
fn number(value: &Value) -> Option<Number> {
    let n = match value {
        Value::Number(n) => n.clone(),
        _ => return None,
    };
    if n.is_f64() {
        let f = n.as_f64()?;
        if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            return Some(Number::from(f as i64));
        }
    }
    Some(n)
}

/// `Schema.Int.check(isGreaterThan(0))` (safe integer).
fn positive_int(value: &Value) -> Option<Number> {
    let n = number(value)?;
    let f = n.as_f64()?;
    if f.fract() != 0.0 || f.abs() > 9_007_199_254_740_991.0 || f <= 0.0 {
        return None;
    }
    Some(n)
}

fn decode_attention(value: &Value) -> Option<IndexMap<String, Value>> {
    let o = value.as_object()?;
    let mut out = IndexMap::new();
    for key in ["enabled", "notifications", "sound"] {
        if let Some(v) = o.get(key) {
            out.insert(key.to_string(), Value::Bool(v.as_bool()?));
        }
    }
    if let Some(v) = o.get("volume") {
        let n = number(v)?;
        let f = n.as_f64()?;
        if !(0.0..=1.0).contains(&f) {
            return None;
        }
        out.insert("volume".into(), Value::Number(n));
    }
    if let Some(v) = o.get("sound_pack") {
        out.insert("sound_pack".into(), Value::String(v.as_str()?.to_string()));
    }
    if let Some(v) = o.get("sounds") {
        out.insert("sounds".into(), decode_sounds(v)?);
    }
    Some(out)
}

/// `Record(AttentionSoundName, optionalKey(String))`: literal keys in literal order, others stripped.
pub fn decode_sounds(value: &Value) -> Option<Value> {
    let o = value.as_object()?;
    let mut out = Map::new();
    for name in ATTENTION_SOUND_NAMES {
        if let Some(v) = o.get(name) {
            out.insert(name.into(), Value::String(v.as_str()?.to_string()));
        }
    }
    Some(Value::Object(out))
}

fn decode_prompt(value: &Value) -> Option<IndexMap<String, Value>> {
    let o = value.as_object()?;
    let mut out = IndexMap::new();
    if let Some(v) = o.get("max_height") {
        out.insert("max_height".into(), Value::Number(positive_int(v)?));
    }
    if let Some(v) = o.get("max_width") {
        let decoded = if v.as_str() == Some("auto") {
            v.clone()
        } else {
            Value::Number(positive_int(v)?)
        };
        out.insert("max_width".into(), decoded);
    }
    Some(out)
}

/// `Cursor = { style?: "block"|"underline"|"line"|"default", blinking?: boolean }`.
pub fn decode_cursor(value: &Value) -> Option<Value> {
    let o = value.as_object()?;
    let mut out = Map::new();
    if let Some(v) = o.get("style") {
        match v.as_str() {
            Some("block" | "underline" | "line" | "default") => {
                out.insert("style".into(), v.clone());
            }
            _ => return None,
        }
    }
    if let Some(v) = o.get("blinking") {
        out.insert("blinking".into(), Value::Bool(v.as_bool()?));
    }
    Some(Value::Object(out))
}

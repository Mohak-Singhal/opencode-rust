//! Expansion of shorthand theme tokens (actions, form fields) into their full per-state definitions.

use super::ACTION_STATES;
use serde_json::Value;

fn expand_actions(def: &mut Value, path: &str) {
    let Some(obj) = def.as_object_mut() else {
        return;
    };
    for (variant, value) in obj.iter_mut() {
        let Some(v) = value.as_object_mut() else {
            continue;
        };
        if !v.get("base").is_some_and(|b| !b.is_null()) {
            continue;
        }
        for state in ACTION_STATES {
            let key = format!("${state}");
            if v.get(&key).is_none_or(|x| x.is_null()) {
                v.insert(key, Value::String(format!("${path}.{variant}.base")));
            }
        }
    }
}

fn expand_formfield(def: &mut Value, path: &str) {
    let Some(v) = def.as_object_mut() else { return };
    if !v.get("base").is_some_and(|b| !b.is_null()) {
        return;
    }
    for state in ACTION_STATES {
        let key = format!("${state}");
        if v.get(&key).is_none_or(|x| x.is_null()) {
            v.insert(key, Value::String(format!("${path}.base")));
        }
    }
}

pub fn expand_tokens(def: &mut Value) {
    if let Some(text) = def.get_mut("text").filter(|t| t.is_object()) {
        let has_base = text.get("base").is_some_and(|b| !b.is_null());
        if text.get("muted").is_none_or(|m| m.is_null()) && has_base {
            text["muted"] = Value::String("$text.base".into());
        }
        // `text.faint` (2.1) defaults to the muted text.
        if text.get("faint").is_none_or(|m| m.is_null())
            && text.get("muted").is_some_and(|m| !m.is_null())
        {
            text["faint"] = Value::String("$text.muted".into());
        }
        if let Some(a) = text.get_mut("action") {
            expand_actions(a, "text.action");
        }
        if let Some(f) = text.get_mut("formfield") {
            expand_formfield(f, "text.formfield");
        }
        if let Some(Value::Object(fb)) = text.get_mut("feedback") {
            for (kind, f) in fb.iter_mut() {
                if let Some(fo) = f.as_object_mut()
                    && fo.get("muted").is_none_or(|m| m.is_null())
                    && fo.get("base").is_some_and(|b| !b.is_null())
                {
                    fo.insert(
                        "muted".into(),
                        Value::String(format!("$text.feedback.{kind}.base")),
                    );
                }
            }
        }
    }
    if let Some(bg) = def.get_mut("background").filter(|t| t.is_object()) {
        if let Some(a) = bg.get_mut("action") {
            expand_actions(a, "background.action");
        }
        if let Some(f) = bg.get_mut("formfield") {
            expand_formfield(f, "background.formfield");
        }
    }
}

pub fn expand(def: &mut Value) {
    expand_tokens(def);
    if let Some(d) = def.get_mut("@dialog").filter(|d| d.is_object()) {
        expand_tokens(d);
        // `@dialog["@footer"]` (2.2): footer overrides, expanded like the dialog's own tokens.
        if let Some(f) = d.get_mut("@footer").filter(|f| f.is_object()) {
            expand_tokens(f);
        }
    }
}

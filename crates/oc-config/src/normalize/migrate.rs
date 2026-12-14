//! v1 migrations (tools, permissions, providers) and diagnostics for unsupported legacy settings.

use serde_json::{Value, json};

use crate::decode::record;
use crate::legacy;
use crate::schema::Provider;

use super::support::{canonical, decode_value, invalid, p, unsupported_if_present, with};
use super::{
    Diagnostic, DiagnosticKind, Diags, MSG_UNSUPPORTED_MODEL, MSG_UNSUPPORTED_VARIANT, Obj,
    UNSUPPORTED_MODEL, UNSUPPORTED_PROVIDER,
};

pub(super) fn migrate_tools(value: Option<&Value>, d: &mut Diags) -> Vec<Value> {
    let Some(value) = value else { return vec![] };
    let Some(o) = record(value) else {
        invalid(p(&["tools"]), d);
        return vec![];
    };
    o.iter()
        .filter_map(|(action, raw)| {
            let enabled = decode_value(Value::as_bool, raw, p(&["tools", action]), d)?;
            Some(json!({
                "action": legacy::normalize_action(action),
                "resource": "*",
                "effect": if enabled { "allow" } else { "deny" },
            }))
        })
        .collect()
}

pub(super) fn migrate_permissions(value: Option<&Value>, d: &mut Diags) -> Vec<Value> {
    let Some(value) = value else { return vec![] };
    if value.is_string() {
        return decode_value(legacy::decode_action, value, p(&["permission"]), d)
            .map(|effect| vec![json!({ "action": "*", "resource": "*", "effect": effect })])
            .unwrap_or_default();
    }
    let Some(o) = record(value) else {
        invalid(p(&["permission"]), d);
        return vec![];
    };
    let mut out = Vec::new();
    for (action, raw) in o {
        if raw.is_string() {
            if let Some(effect) =
                decode_value(legacy::decode_action, raw, p(&["permission", action]), d)
            {
                out.push(json!({ "action": legacy::normalize_action(action), "resource": "*", "effect": effect }));
            }
            continue;
        }
        let Some(entries) = record(raw) else {
            invalid(p(&["permission", action]), d);
            continue;
        };
        for (index, (resource, effect)) in entries.iter().enumerate() {
            let path = p(&["permission", action, &index.to_string()]);
            if let Some(effect) = decode_value(legacy::decode_action, effect, path, d) {
                out.push(json!({ "action": legacy::normalize_action(action), "resource": resource, "effect": effect }));
            }
        }
    }
    out
}

pub(super) fn migrate_providers(value: Option<&Value>, d: &mut Diags) -> Obj {
    let Some(value) = value else {
        return Obj::new();
    };
    let Some(o) = record(value) else {
        invalid(p(&["provider"]), d);
        return Obj::new();
    };
    let mut candidates: Vec<(String, String, Value)> = Vec::new();
    for (name, raw) in o {
        let path = p(&["provider", name]);
        diagnose_provider_unsupported(raw, &path, d);
        if invalid_provider_overlays(raw, &path, d) {
            continue;
        }
        let Some(provider) = decode_value(legacy::decode_provider, raw, path, d) else {
            continue;
        };
        let destination = legacy::provider_id(name);
        candidates.push((
            name.clone(),
            destination,
            canonical::<Provider>(legacy::migrate_provider(name, &provider)),
        ));
    }
    let current: Vec<String> = candidates
        .iter()
        .filter(|(name, dest, _)| name == dest)
        .map(|(_, dest, _)| dest.clone())
        .collect();
    let mut result = Obj::new();
    for (name, destination, provider) in candidates {
        if name != destination && current.contains(&destination) {
            continue;
        }
        result.insert(destination, provider);
    }
    result
}

fn invalid_provider_overlays(value: &Value, path: &[String], d: &mut Diags) -> bool {
    let Some(options) = record(value)
        .and_then(|o| o.get("options"))
        .and_then(record)
    else {
        return false;
    };
    let headers_invalid = options.get("headers").is_some_and(|h| match h {
        Value::Object(m) => m.values().any(|v| !v.is_string()),
        _ => true,
    });
    let body_invalid = options.get("body").is_some_and(|b| !b.is_object());
    if headers_invalid {
        invalid([path, &p(&["options", "headers"])].concat(), d);
    }
    if body_invalid {
        invalid([path, &p(&["options", "body"])].concat(), d);
    }
    headers_invalid || body_invalid
}

fn diagnose_provider_unsupported(value: &Value, path: &[String], d: &mut Diags) {
    let Some(o) = record(value) else { return };
    for key in UNSUPPORTED_PROVIDER {
        unsupported_if_present(o, key, with(path, key), d);
    }
    let Some(models) = o.get("models").and_then(record) else {
        return;
    };
    for (name, model) in models {
        let Some(m) = record(model) else { continue };
        let base = [path, &p(&["models", name])].concat();
        for key in UNSUPPORTED_MODEL {
            unsupported_if_present(m, key, with(&base, key), d);
        }
        if m.get("status").is_some_and(|s| s != "deprecated") {
            unsupported_if_present(m, "status", with(&base, "status"), d);
        }
        if m.get("interleaved").is_some_and(Value::is_boolean) {
            unsupported_if_present(m, "interleaved", with(&base, "interleaved"), d);
        }
    }
}

pub(super) fn diagnose_agent_unsupported(value: Option<&Value>, path: &[String], d: &mut Diags) {
    let Some(o) = value.and_then(record) else {
        return;
    };
    for (name, agent) in o {
        let Some(a) = record(agent) else { continue };
        let base = with(path, name);
        unsupported_if_present(a, "name", with(&base, "name"), d);
        diagnose_selection(a, &base, d);
    }
}

pub(super) fn diagnose_selection_map(value: Option<&Value>, path: &[String], d: &mut Diags) {
    let Some(o) = value.and_then(record) else {
        return;
    };
    for (name, entry) in o {
        if let Some(e) = record(entry) {
            diagnose_selection(e, &with(path, name), d);
        }
    }
}

fn diagnose_selection(value: &Obj, path: &[String], d: &mut Diags) {
    let model = value.get("model").and_then(Value::as_str);
    let model_valid = model.is_some_and(|m| legacy::model_selection(Some(m), None).is_some());
    if model.is_some() && !model_valid {
        d.push(Diagnostic {
            kind: DiagnosticKind::Unsupported,
            path: with(path, "model"),
            message: MSG_UNSUPPORTED_MODEL,
        });
    }
    if let Some(variant) = value.get("variant").and_then(Value::as_str)
        && (!model_valid || variant.is_empty() || variant.contains('#'))
    {
        d.push(Diagnostic {
            kind: DiagnosticKind::Unsupported,
            path: with(path, "variant"),
            message: MSG_UNSUPPORTED_VARIANT,
        });
    }
}

//! Migration of the v1 `provider` config section to the current shape (`v1/config/migrate.ts`).

use crate::catalog::types::{aisdk, compatibility_from_interleaved};
use crate::json::Object;
use serde_json::{Value, json};

/// `ConfigMigrateV1.providerID`: renamed retired provider ids.
pub fn migrate_provider_id(input: &str) -> &str {
    match input {
        "azure-cognitive-services" => "azure",
        "google-vertex-anthropic" => "google-vertex",
        other => other,
    }
}

fn obj(v: Option<&Value>) -> Option<&Object> {
    v.and_then(Value::as_object)
}

fn put(out: &mut Object, key: &str, value: Option<Value>) {
    if let Some(v) = value
        && !v.is_null()
    {
        out.insert(key.into(), v);
    }
}

const SETTINGS_KNOWN: &[&str] = &[
    "timeout",
    "headerTimeout",
    "chunkTimeout",
    "compaction",
    "transport",
    "encoding",
    "tls",
];
const MODEL_SETTINGS_KNOWN: &[&str] = &["compaction", "encoding"];

/// Model options read before the request is built; v1's `@ai-sdk/openai-compatible` sent every other
/// one verbatim in the request body (`ConfigProviderOptionsV1.compatibleModel`).
const COMPATIBLE_KEYS: &[&str] = &[
    "apiKey",
    "baseURL",
    "headers",
    "body",
    "extraBody",
    "timeout",
    "chunkTimeout",
    "headerTimeout",
    "disabled",
    "reasoningEffort",
    "textVerbosity",
    "user",
    "strictJsonSchema",
];

/// `ConfigProviderOptionsV1.compatibleModel`: the read options as settings, the rest as the body.
pub fn compatible_model(options: &Object) -> (Object, Option<Object>) {
    let settings: Object = options
        .iter()
        .filter(|(k, _)| COMPATIBLE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let body: Object = options
        .iter()
        .filter(|(k, _)| !COMPATIBLE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (settings, (!body.is_empty()).then_some(body))
}

/// `packageSpecifier`: built-in provider routes are already native package specifiers; only npm
/// packages load through the AI SDK.
fn package_specifier(npm: &str) -> String {
    let name = crate::catalog::types::package_name(npm);
    if name.starts_with("@opencode/ai/") {
        name
    } else {
        aisdk(npm)
    }
}

/// Schema-encode settings: declared keys first, then the rest in input order.
fn canonical_settings(settings: &Object, known: &[&str]) -> Object {
    let mut out = Object::new();
    for k in known {
        if let Some(v) = settings.get(*k) {
            out.insert((*k).to_string(), v.clone());
        }
    }
    for (k, v) in settings {
        if !known.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// `ConfigProviderOptionsV1.provider`.
fn split_options(options: &Object) -> (Object, Option<Value>, Option<Value>) {
    let settings: Object = options
        .iter()
        .filter(|(k, _)| k.as_str() != "headers" && k.as_str() != "body")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let headers = obj(options.get("headers")).map(|h| {
        Value::Object(
            h.iter()
                .filter(|(_, v)| v.is_string())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    });
    let body = obj(options.get("body")).map(|b| Value::Object(b.clone()));
    (settings, headers, body)
}

fn int(value: &Value) -> Option<Value> {
    value.as_f64().map(|v| json!(v.trunc() as i64))
}

/// Drop `blockBinding: false` markers from the `thinking` / `reasoningConfig` settings.
fn strip_block_binding(settings: &mut Object) {
    for key in ["thinking", "reasoningConfig"] {
        let Some(Value::Object(inner)) = settings.get(key) else {
            continue;
        };
        if inner.get("blockBinding") != Some(&Value::Bool(false)) {
            continue;
        }
        let rest: Object = inner
            .iter()
            .filter(|(k, _)| k.as_str() != "blockBinding")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if rest.is_empty() {
            settings.shift_remove(key);
        } else {
            settings.insert(key.into(), Value::Object(rest));
        }
    }
}

fn migrate_cost(info: &Object) -> Option<Value> {
    obj(info.get("cost")).map(|cost| {
        let entry = |c: &Object, tier: Option<Value>| {
            let mut e = Object::new();
            put(&mut e, "tier", tier);
            put(&mut e, "input", c.get("input").cloned());
            put(&mut e, "output", c.get("output").cloned());
            let mut cache = Object::new();
            put(&mut cache, "read", c.get("cache_read").cloned());
            put(&mut cache, "write", c.get("cache_write").cloned());
            e.insert("cache".into(), Value::Object(cache));
            Value::Object(e)
        };
        let mut items = vec![entry(cost, None)];
        if let Some(over) = obj(cost.get("context_over_200k")) {
            items.push(entry(
                over,
                Some(json!({"type": "context", "size": 200000})),
            ));
        }
        Value::Array(items)
    })
}

fn migrate_capabilities(info: &Object) -> Option<Value> {
    let modalities = obj(info.get("modalities"));
    if info.get("tool_call").is_some()
        || modalities.and_then(|m| m.get("input")).is_some()
        || modalities.and_then(|m| m.get("output")).is_some()
    {
        Some(json!({
            "tools": info.get("tool_call").cloned().unwrap_or(json!(true)),
            "input": modalities.and_then(|m| m.get("input")).cloned().unwrap_or(json!(["text", "image"])),
            "output": modalities.and_then(|m| m.get("output")).cloned().unwrap_or(json!(["text"])),
        }))
    } else {
        None
    }
}

fn migrate_model(info: &Object, npm: Option<&str>) -> Object {
    let options = obj(info.get("options"));
    let block_binding_off = |key: &str| {
        options
            .and_then(|o| o.get(key))
            .and_then(|v| v.get("blockBinding"))
            == Some(&Value::Bool(false))
    };
    let disable_binding = block_binding_off("thinking") || block_binding_off("reasoningConfig");
    let mut settings: Option<Object> = options.cloned();
    if let (Some(settings), true) = (settings.as_mut(), disable_binding) {
        strip_block_binding(settings);
    }
    let mut compatibility = info
        .get("interleaved")
        .and_then(compatibility_from_interleaved);
    if disable_binding {
        let mut c = compatibility.unwrap_or_default();
        c.supports_thinking_block_binding = Some(false);
        compatibility = Some(c);
    }
    let cost = migrate_cost(info);
    let capabilities = migrate_capabilities(info);
    let provider = obj(info.get("provider"));
    let model_npm = provider.and_then(|p| p.get("npm")).and_then(Value::as_str);
    let compatible = model_npm.or(npm) == Some("@ai-sdk/openai-compatible");
    let split = |input: &Object| -> (Object, Option<Object>) {
        if compatible {
            compatible_model(input)
        } else {
            (input.clone(), None)
        }
    };
    let migrated = settings.as_ref().map(split);
    let body = migrated.as_ref().and_then(|(_, b)| b.clone());
    let settings = migrated.map(|(s, _)| s);
    let package = model_npm
        .filter(|n| !n.is_empty())
        .map(|n| json!(package_specifier(n)));
    let api = provider
        .and_then(|p| p.get("api"))
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty());
    let settings = match (api, settings) {
        (Some(api), s) => {
            let mut s = s.unwrap_or_default();
            s.insert("baseURL".into(), json!(api));
            Some(s)
        }
        (None, s) => s,
    };
    let variants = obj(info.get("variants")).map(|variants| {
        Value::Array(
            variants
                .iter()
                .map(|(id, options)| {
                    let mut v = Object::new();
                    v.insert("id".into(), json!(id));
                    if let Some(o) = options.as_object() {
                        let (settings, body) = split(o);
                        v.insert(
                            "settings".into(),
                            Value::Object(canonical_settings(&settings, MODEL_SETTINGS_KNOWN)),
                        );
                        put(&mut v, "body", body.map(Value::Object));
                    }
                    Value::Object(v)
                })
                .collect(),
        )
    });
    let limit = obj(info.get("limit")).map(|l| {
        let mut out = Object::new();
        put(&mut out, "context", l.get("context").and_then(int));
        put(&mut out, "input", l.get("input").and_then(int));
        put(&mut out, "output", l.get("output").and_then(int));
        Value::Object(out)
    });
    let mut out = Object::new();
    put(&mut out, "modelID", info.get("id").cloned());
    put(&mut out, "family", info.get("family").cloned());
    put(&mut out, "name", info.get("name").cloned());
    put(
        &mut out,
        "compatibility",
        compatibility.map(|c| serde_json::to_value(c).unwrap_or(Value::Null)),
    );
    put(&mut out, "package", package);
    put(
        &mut out,
        "settings",
        settings.map(|s| Value::Object(canonical_settings(&s, MODEL_SETTINGS_KNOWN))),
    );
    put(&mut out, "headers", info.get("headers").cloned());
    put(&mut out, "body", body.map(Value::Object));
    put(&mut out, "capabilities", capabilities);
    put(&mut out, "variants", variants);
    put(&mut out, "cost", cost);
    put(
        &mut out,
        "disabled",
        (info.get("status").and_then(Value::as_str) == Some("deprecated")).then(|| json!(true)),
    );
    put(&mut out, "limit", limit);
    out
}

fn migrate_standard(info: &Object) -> Object {
    // V1 `setCacheKey` toggled `prompt_cache_key` for the whole provider; it is not a provider package setting.
    let rest = obj(info.get("options")).map(|o| {
        let mut rest = o.clone();
        rest.shift_remove("setCacheKey");
        rest
    });
    let set_cache_key = obj(info.get("options"))
        .and_then(|o| o.get("setCacheKey"))
        .cloned();
    let options = rest.as_ref();
    let split = options.map(split_options);
    let api = info
        .get("api")
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty());
    let settings = match (api, &split) {
        (Some(api), split) => {
            let mut s = split.as_ref().map(|s| s.0.clone()).unwrap_or_default();
            s.insert("baseURL".into(), json!(api));
            Some(s)
        }
        (None, Some(split)) => Some(split.0.clone()),
        (None, None) => None,
    };
    let npm = info.get("npm").and_then(Value::as_str);
    let package = npm
        .filter(|n| !n.is_empty())
        .map(|n| json!(package_specifier(n)));
    let models = obj(info.get("models")).map(|models| {
        Value::Object(
            models
                .iter()
                .filter_map(|(name, model)| {
                    model
                        .as_object()
                        .map(|m| (name.clone(), Value::Object(migrate_model(m, npm))))
                })
                .collect(),
        )
    });
    let mut out = Object::new();
    put(&mut out, "name", info.get("name").cloned());
    put(&mut out, "env", info.get("env").cloned());
    put(&mut out, "package", package);
    put(
        &mut out,
        "compatibility",
        set_cache_key.map(|v| json!({"supportsPromptCacheKey": v})),
    );
    put(
        &mut out,
        "settings",
        settings.map(|s| Value::Object(canonical_settings(&s, SETTINGS_KNOWN))),
    );
    put(
        &mut out,
        "headers",
        split.as_ref().and_then(|s| s.1.clone()),
    );
    put(&mut out, "body", split.as_ref().and_then(|s| s.2.clone()));
    put(&mut out, "models", models);
    out
}

/// Insert `key` keeping the schema field order of `Config.Provider`.
fn reorder_provider(input: Object) -> Object {
    const ORDER: &[&str] = &[
        "canonical",
        "name",
        "env",
        "package",
        "compatibility",
        "settings",
        "headers",
        "body",
        "models",
    ];
    let mut out = Object::new();
    for key in ORDER {
        if let Some(v) = input.get(*key) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    out
}

/// `ConfigMigrateV1.migrateProvider(sourceID, info)` (canonically encoded).
pub fn migrate_provider(source_id: &str, info: &Object) -> Object {
    let mut migrated = migrate_standard(info);
    match source_id {
        "azure-cognitive-services" => {
            if let Some(Value::Array(env)) = migrated.get("env").cloned() {
                let filtered: Vec<Value> = env
                    .into_iter()
                    .filter(|v| v.as_str() != Some("AZURE_COGNITIVE_SERVICES_RESOURCE_NAME"))
                    .collect();
                migrated.insert("env".into(), Value::Array(filtered));
            }
            let npm = info.get("npm").and_then(Value::as_str);
            let api = info
                .get("api")
                .and_then(Value::as_str)
                .filter(|a| !a.is_empty());
            if npm == Some("@ai-sdk/openai-compatible") && api.is_none() {
                let mut settings = obj(migrated.get("settings")).cloned().unwrap_or_default();
                settings.insert(
                    "baseURL".into(),
                    json!("https://${AZURE_COGNITIVE_SERVICES_RESOURCE_NAME}.cognitiveservices.azure.com/openai"),
                );
                migrated.insert(
                    "settings".into(),
                    Value::Object(canonical_settings(&settings, SETTINGS_KNOWN)),
                );
            }
        }
        "google-vertex-anthropic" => {
            let package = migrated
                .shift_remove("package")
                .unwrap_or_else(|| json!(aisdk("@ai-sdk/google-vertex/anthropic")));
            if let Some(Value::Object(models)) = migrated.get_mut("models") {
                for model in models.values_mut() {
                    if let Value::Object(m) = model
                        && !m.contains_key("package")
                    {
                        m.insert("package".into(), package.clone());
                        *m = reorder_model(std::mem::take(m));
                    }
                }
            }
        }
        _ => {}
    }
    reorder_provider(migrated)
}

fn reorder_model(input: Object) -> Object {
    const ORDER: &[&str] = &[
        "modelID",
        "family",
        "name",
        "releaseDate",
        "compatibility",
        "package",
        "settings",
        "headers",
        "body",
        "capabilities",
        "variants",
        "cost",
        "disabled",
        "limit",
    ];
    let mut out = Object::new();
    for key in ORDER {
        if let Some(v) = input.get(*key) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    out
}

/// Structural validation of a v1 provider entry (`ConfigProviderV1.Info` decoding plus the overlay
/// checks of `invalidProviderOverlays`); invalid entries are skipped.
fn valid_v1_provider(info: &Object) -> bool {
    let string = |key: &str| info.get(key).map(Value::is_string).unwrap_or(true);
    let strings = |key: &str| match info.get(key) {
        None => true,
        Some(Value::Array(items)) => items.iter().all(Value::is_string),
        Some(_) => false,
    };
    if !(string("api") && string("name") && string("id") && string("npm")) {
        return false;
    }
    if !(strings("env") && strings("whitelist") && strings("blacklist")) {
        return false;
    }
    if let Some(options) = info.get("options") {
        let Some(options) = options.as_object() else {
            return false;
        };
        if let Some(headers) = options.get("headers") {
            match headers.as_object() {
                Some(h) if h.values().all(Value::is_string) => {}
                _ => return false,
            }
        }
        if let Some(body) = options.get("body")
            && !body.is_object()
        {
            return false;
        }
    }
    match info.get("models") {
        None => true,
        Some(Value::Object(models)) => models.values().all(Value::is_object),
        Some(_) => false,
    }
}

/// Migrate a v1 `provider` section into a v2 `providers` section. A renamed provider is skipped when
/// the destination id is configured directly.
pub fn migrate_v1_providers(section: &Value) -> Value {
    let Some(object) = section.as_object() else {
        return json!({});
    };
    let candidates: Vec<(String, String, Object)> = object
        .iter()
        .filter_map(|(name, raw)| {
            let info = raw.as_object()?;
            if !valid_v1_provider(info) {
                return None;
            }
            Some((
                name.clone(),
                migrate_provider_id(name).to_string(),
                migrate_provider(name, info),
            ))
        })
        .collect();
    let current: Vec<String> = candidates
        .iter()
        .filter(|(n, d, _)| n == d)
        .map(|(_, d, _)| d.clone())
        .collect();
    let mut result = Object::new();
    for (name, destination, provider) in candidates {
        if name != destination && current.contains(&destination) {
            continue;
        }
        result.insert(destination, Value::Object(provider));
    }
    Value::Object(result)
}

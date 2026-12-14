//! v1 provider and model schemas (`v1/config/provider.ts`, `provider-options.ts`, `migrate.ts`):
//! decoding, provider options and migration to v2 providers.

use indexmap::IndexMap;
use serde_json::{Map, Number, Value, json};

use crate::decode::{Object, finite, literal, opt, opt_with, positive_int, record};

use super::{aisdk, insert_opt, truthy};

/// Decoded v1 provider. Records keep the decoded key order (declared fields first, then rest).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderV1 {
    pub api: Option<String>,
    pub name: Option<String>,
    pub env: Option<Vec<String>>,
    pub npm: Option<String>,
    pub options: Option<Map<String, Value>>,
    pub models: Option<IndexMap<String, ModelV1>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostV1 {
    pub input: Number,
    pub output: Number,
    pub cache_read: Option<Number>,
    pub cache_write: Option<Number>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelV1 {
    pub id: Option<String>,
    pub name: Option<String>,
    pub family: Option<String>,
    pub tool_call: Option<bool>,
    pub interleaved: Option<Value>,
    pub cost: Option<(CostV1, Option<CostV1>)>,
    /// `{context?, input?, output?}` (each optional since 2.2.7).
    pub limit: Option<(Option<Number>, Option<Number>, Option<Number>)>,
    pub modalities_input: Option<Vec<String>>,
    pub modalities_output: Option<Vec<String>>,
    pub status: Option<String>,
    pub provider_npm: Option<String>,
    pub provider_api: Option<String>,
    pub options: Option<Map<String, Value>>,
    pub headers: Option<IndexMap<String, String>>,
    pub variants: Option<IndexMap<String, Map<String, Value>>>,
}

fn decode_cost_v1(value: &Value) -> Option<CostV1> {
    let o = record(value)?;
    Some(CostV1 {
        input: crate::decode::req_with(o, "input", finite)?,
        output: crate::decode::req_with(o, "output", finite)?,
        cache_read: opt_with(o, "cache_read", finite)?,
        cache_write: opt_with(o, "cache_write", finite)?,
    })
}

const MODALITIES: &[&str] = &["text", "audio", "image", "video", "pdf"];

fn decode_modalities(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| literal(v, MODALITIES).map(str::to_string))
        .collect()
}

/// Struct-with-rest decoding: declared fields (in schema order) then rest keys in input order.
fn reorder(o: &Object, declared: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for key in declared {
        if let Some(v) = o.get(*key) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    for (k, v) in o {
        if !declared.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

pub fn decode_model_v1(value: &Value) -> Option<ModelV1> {
    let o = record(value)?;
    let _: Option<String> = opt(o, "release_date")?;
    let _: Option<bool> = opt(o, "attachment")?;
    let _: Option<bool> = opt(o, "reasoning")?;
    let _: Option<bool> = opt(o, "temperature")?;
    let _: Option<bool> = opt(o, "experimental")?;
    let interleaved = opt_with(o, "interleaved", |v| match v {
        Value::Bool(_) | Value::String(_) => Some(v.clone()),
        Value::Object(m) => {
            m.get("field")?.as_str()?;
            Some(json!({ "field": m["field"] }))
        }
        _ => None,
    })?;
    let cost = opt_with(o, "cost", |v| {
        let c = record(v)?;
        let base = decode_cost_v1(v)?;
        let over = opt_with(c, "context_over_200k", decode_cost_v1)?;
        Some((base, over))
    })?;
    let limit = opt_with(o, "limit", |v| {
        let l = record(v)?;
        Some((
            opt_with(l, "context", finite)?,
            opt_with(l, "input", finite)?,
            opt_with(l, "output", finite)?,
        ))
    })?;
    let (modalities_input, modalities_output) = match o.get("modalities") {
        None => (None, None),
        Some(m) => {
            let m = record(m)?;
            (
                opt_with(m, "input", decode_modalities)?,
                opt_with(m, "output", decode_modalities)?,
            )
        }
    };
    let status = opt_with(o, "status", |v| {
        literal(v, &["alpha", "beta", "deprecated", "active"]).map(str::to_string)
    })?;
    let (provider_npm, provider_api) = match o.get("provider") {
        None => (None, None),
        Some(p) => {
            let p = record(p)?;
            (opt(p, "npm")?, opt(p, "api")?)
        }
    };
    let variants = opt_with(o, "variants", |v| {
        record(v)?
            .iter()
            .map(|(k, item)| {
                let i = record(item)?;
                let _: Option<bool> = opt(i, "disabled")?;
                Some((k.clone(), reorder(i, &["disabled"])))
            })
            .collect::<Option<IndexMap<_, _>>>()
    })?;
    Some(ModelV1 {
        id: opt(o, "id")?,
        name: opt(o, "name")?,
        family: opt(o, "family")?,
        tool_call: opt(o, "tool_call")?,
        interleaved,
        cost,
        limit,
        modalities_input,
        modalities_output,
        status,
        provider_npm,
        provider_api,
        options: opt_with(o, "options", |v| record(v).cloned())?,
        headers: opt(o, "headers")?,
        variants,
    })
}

const PROVIDER_OPTION_FIELDS: &[&str] = &[
    "apiKey",
    "baseURL",
    "enterpriseUrl",
    "setCacheKey",
    "timeout",
    "headerTimeout",
    "chunkTimeout",
];

fn positive_or_false(v: &Value) -> Option<Value> {
    if v == &Value::Bool(false) {
        return Some(v.clone());
    }
    positive_int(v).map(|n| json!(n))
}

pub fn decode_provider(value: &Value) -> Option<ProviderV1> {
    let o = record(value)?;
    let _: Option<String> = opt(o, "id")?;
    let _: Option<Vec<String>> = opt(o, "whitelist")?;
    let _: Option<Vec<String>> = opt(o, "blacklist")?;
    let options = opt_with(o, "options", |v| {
        let m = record(v)?;
        let _: Option<String> = opt(m, "apiKey")?;
        let _: Option<String> = opt(m, "baseURL")?;
        let _: Option<String> = opt(m, "enterpriseUrl")?;
        let _: Option<bool> = opt(m, "setCacheKey")?;
        opt_with(m, "timeout", positive_or_false)?;
        opt_with(m, "headerTimeout", positive_or_false)?;
        opt_with(m, "chunkTimeout", positive_int)?;
        Some(reorder(m, PROVIDER_OPTION_FIELDS))
    })?;
    Some(ProviderV1 {
        api: opt(o, "api")?,
        name: opt(o, "name")?,
        env: opt(o, "env")?,
        npm: opt(o, "npm")?,
        options,
        models: opt_with(o, "models", |v| {
            record(v)?
                .iter()
                .map(|(k, m)| Some((k.clone(), decode_model_v1(m)?)))
                .collect()
        })?,
    })
}

fn is_record(v: &Value) -> bool {
    v.is_object()
}

/// `ConfigProviderOptionsV1.provider`
fn provider_options(
    options: &Map<String, Value>,
) -> (Map<String, Value>, Option<Value>, Option<Value>) {
    let settings: Map<String, Value> = options
        .iter()
        .filter(|(k, _)| *k != "headers" && *k != "body")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let headers = options.get("headers").filter(|h| is_record(h)).map(|h| {
        Value::Object(
            h.as_object()
                .expect("filtered by is_record")
                .iter()
                .filter(|(_, v)| v.is_string())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    });
    let body = options.get("body").filter(|b| is_record(b)).cloned();
    (settings, headers, body)
}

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

/// `compatibleModel`: the read options as settings, the rest as the request body (`None` when empty).
pub fn compatible_model(
    options: &Map<String, Value>,
) -> (Map<String, Value>, Option<Map<String, Value>>) {
    let settings: Map<String, Value> = options
        .iter()
        .filter(|(k, _)| COMPATIBLE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let body: Map<String, Value> = options
        .iter()
        .filter(|(k, _)| !COMPATIBLE_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (settings, (!body.is_empty()).then_some(body))
}

/// `packageSpecifier`: built-in provider routes are already native package specifiers; only npm
/// packages load through the AI SDK.
fn package_specifier(npm: &str) -> String {
    let name = if let Some(rest) = npm.strip_prefix("@opencode-ai/ai/") {
        format!("@opencode/ai/{rest}")
    } else {
        npm.strip_prefix("aisdk:").unwrap_or(npm).to_string()
    };
    if name.starts_with("@opencode/ai/") {
        name
    } else {
        aisdk(npm)
    }
}

fn migrate_model(info: &ModelV1, npm: Option<&str>) -> Map<String, Value> {
    let binding_off = |key: &str| {
        info.options
            .as_ref()
            .and_then(|o| o.get(key))
            .and_then(|v| v.as_object())
            .and_then(|v| v.get("blockBinding"))
            == Some(&Value::Bool(false))
    };
    let disable_binding = binding_off("thinking") || binding_off("reasoningConfig");
    let mut options = info.options.clone();
    if let Some(options) = options.as_mut()
        && disable_binding
    {
        drop_disabled_binding_flags(options);
    }
    let compatible = info.provider_npm.as_deref().or(npm) == Some("@ai-sdk/openai-compatible");
    let split = |input: &Map<String, Value>| -> (Map<String, Value>, Option<Map<String, Value>>) {
        if compatible {
            compatible_model(input)
        } else {
            (input.clone(), None)
        }
    };
    let migrated = options.as_ref().map(split);
    let settings = migrated.as_ref().map(|(s, _)| s.clone());
    let body = migrated.and_then(|(_, b)| b);
    let compatibility = model_compatibility(info, disable_binding);
    let cost = model_cost(info);
    let capabilities = model_capabilities(info);
    let settings = match (&info.provider_api, settings) {
        (Some(api), s) => {
            let mut s = s.unwrap_or_default();
            s.insert("baseURL".into(), Value::String(api.clone()));
            Some(Value::Object(s))
        }
        (None, s) => s.map(Value::Object),
    };
    let mut out = Map::new();
    insert_opt(&mut out, "modelID", info.id.clone().map(Value::String));
    insert_opt(&mut out, "family", info.family.clone().map(Value::String));
    insert_opt(&mut out, "name", info.name.clone().map(Value::String));
    insert_opt(&mut out, "compatibility", compatibility);
    insert_opt(
        &mut out,
        "package",
        info.provider_npm
            .as_deref()
            .filter(|n| !n.is_empty())
            .map(|n| json!(package_specifier(n))),
    );
    insert_opt(&mut out, "settings", settings);
    insert_opt(&mut out, "capabilities", capabilities);
    insert_opt(&mut out, "headers", info.headers.as_ref().map(|h| json!(h)));
    insert_opt(&mut out, "body", body.map(Value::Object));
    insert_opt(
        &mut out,
        "variants",
        info.variants.as_ref().map(|v| {
            Value::Array(
                v.iter()
                    .map(|(id, options)| {
                        let (settings, body) = split(options);
                        let mut variant = Map::new();
                        variant.insert("id".into(), json!(id));
                        variant.insert("settings".into(), Value::Object(settings));
                        insert_opt(&mut variant, "body", body.map(Value::Object));
                        Value::Object(variant)
                    })
                    .collect(),
            )
        }),
    );
    insert_opt(&mut out, "cost", cost);
    if info.status.as_deref() == Some("deprecated") {
        out.insert("disabled".into(), Value::Bool(true));
    }
    if let Some(limit) = model_limit(info) {
        out.insert("limit".into(), limit);
    }
    out
}

/// Removes the `blockBinding: false` marker from the thinking options, dropping keys left empty.
fn drop_disabled_binding_flags(options: &mut Map<String, Value>) {
    for key in ["thinking", "reasoningConfig"] {
        let Some(Value::Object(inner)) = options.get(key) else {
            continue;
        };
        if inner.get("blockBinding") != Some(&Value::Bool(false)) {
            continue;
        }
        let mut rest = inner.clone();
        rest.remove("blockBinding");
        if !rest.is_empty() {
            options.insert(key.into(), Value::Object(rest));
            continue;
        }
        options.shift_remove(key);
    }
}

/// `Model.compatibility(interleaved)` plus the thinking-block-binding switch.
fn model_compatibility(info: &ModelV1, disable_binding: bool) -> Option<Value> {
    let compatibility = match &info.interleaved {
        Some(Value::String(s)) => Some(json!({ "reasoningField": s })),
        Some(Value::Object(m)) => m
            .get("field")
            .and_then(Value::as_str)
            .map(|f| json!({ "reasoningField": f })),
        _ => None,
    };
    let compatibility = if disable_binding {
        let mut c = compatibility
            .and_then(|c| c.as_object().cloned())
            .unwrap_or_default();
        c.insert("supportsThinkingBlockBinding".into(), Value::Bool(false));
        Some(Value::Object(c))
    } else {
        compatibility
    };
    compatibility
}

fn model_cost(info: &ModelV1) -> Option<Value> {
    info.cost.as_ref().map(|(base, over)| {
        let tier = |c: &CostV1| {
            let mut cache = Map::new();
            insert_opt(&mut cache, "read", c.cache_read.clone().map(Value::Number));
            insert_opt(&mut cache, "write", c.cache_write.clone().map(Value::Number));
            (c.input.clone(), c.output.clone(), cache)
        };
        let (i, o, cache) = tier(base);
        let mut list = vec![json!({ "input": i, "output": o, "cache": cache })];
        if let Some(over) = over {
            let (i, o, cache) = tier(over);
            list.push(json!({ "tier": { "type": "context", "size": 200000 }, "input": i, "output": o, "cache": cache }));
        }
        Value::Array(list)
    })
}

fn model_capabilities(info: &ModelV1) -> Option<Value> {
    // Only the given capabilities (2.2.7): unset ones fall back to the base model's, then the defaults.
    if info.tool_call.is_some()
        || info.modalities_input.is_some()
        || info.modalities_output.is_some()
    {
        let mut c = Map::new();
        insert_opt(&mut c, "tools", info.tool_call.map(Value::Bool));
        insert_opt(
            &mut c,
            "input",
            info.modalities_input.as_ref().map(|v| json!(v)),
        );
        insert_opt(
            &mut c,
            "output",
            info.modalities_output.as_ref().map(|v| json!(v)),
        );
        Some(Value::Object(c))
    } else {
        None
    }
}

fn model_limit(info: &ModelV1) -> Option<Value> {
    let (context, input, output) = info.limit.as_ref()?;
    let mut limit = Map::new();
    insert_opt(
        &mut limit,
        "context",
        context.as_ref().map(|c| json!(trunc_int(c))),
    );
    insert_opt(
        &mut limit,
        "input",
        input.as_ref().map(|i| json!(trunc_int(i))),
    );
    insert_opt(
        &mut limit,
        "output",
        output.as_ref().map(|o| json!(trunc_int(o))),
    );
    Some(Value::Object(limit))
}

/// `Math.max(MIN_SAFE_INTEGER, Math.min(MAX_SAFE_INTEGER, Math.trunc(value)))`
fn trunc_int(n: &Number) -> i64 {
    const MAX: f64 = 9_007_199_254_740_991.0;
    if let Some(i) = n.as_i64() {
        return i.clamp(-(MAX as i64), MAX as i64);
    }
    let f = n.as_f64().unwrap_or(0.0).trunc().clamp(-MAX, MAX);
    f as i64
}

fn migrate_standard_provider(info: &ProviderV1) -> Map<String, Value> {
    // V1 `setCacheKey` toggled `prompt_cache_key` for the whole provider; it is not a provider package setting.
    let mut rest = info.options.clone().unwrap_or_default();
    let set_cache_key = rest.shift_remove("setCacheKey");
    let (settings, headers, body) = provider_options(&rest);
    let mut out = Map::new();
    insert_opt(&mut out, "name", info.name.clone().map(Value::String));
    insert_opt(&mut out, "env", info.env.as_ref().map(|e| json!(e)));
    insert_opt(
        &mut out,
        "package",
        info.npm
            .as_deref()
            .filter(|n| !n.is_empty())
            .map(|n| json!(package_specifier(n))),
    );
    insert_opt(
        &mut out,
        "compatibility",
        set_cache_key.map(|v| json!({ "supportsPromptCacheKey": v })),
    );
    let settings = match (&info.api, &info.options) {
        (Some(api), _) if !api.is_empty() => {
            // `options.baseURL || api` (2.2.7): an explicit base URL wins over the provider's `api`.
            let mut s = settings;
            if !s.get("baseURL").is_some_and(truthy) {
                s.insert("baseURL".into(), Value::String(api.clone()));
            }
            Some(Value::Object(s))
        }
        (_, Some(_)) => Some(Value::Object(settings)),
        _ => None,
    };
    insert_opt(&mut out, "settings", settings);
    if info.options.is_some() {
        insert_opt(&mut out, "headers", headers);
        insert_opt(&mut out, "body", body);
    }
    insert_opt(
        &mut out,
        "models",
        info.models.as_ref().map(|m| {
            Value::Object(
                m.iter()
                    .map(|(name, model)| {
                        (
                            name.clone(),
                            Value::Object(migrate_model(model, info.npm.as_deref())),
                        )
                    })
                    .collect(),
            )
        }),
    );
    out
}

/// `ConfigMigrateV1.migrateProvider` (not yet canonicalized).
pub fn migrate_provider(source_id: &str, info: &ProviderV1) -> Value {
    let mut migrated = migrate_standard_provider(info);
    match source_id {
        "azure-cognitive-services" => {
            if let Some(Value::Array(env)) = migrated.get_mut("env") {
                env.retain(|n| n != "AZURE_COGNITIVE_SERVICES_RESOURCE_NAME");
            }
            if info.npm.as_deref() == Some("@ai-sdk/openai-compatible")
                && info.api.as_deref().unwrap_or("").is_empty()
            {
                let mut settings = migrated
                    .get("settings")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                settings.insert(
                    "baseURL".into(),
                    json!("https://${AZURE_COGNITIVE_SERVICES_RESOURCE_NAME}.cognitiveservices.azure.com/openai"),
                );
                migrated.insert("settings".into(), Value::Object(settings));
            }
        }
        "google-vertex-anthropic" => {
            let package = migrated
                .shift_remove("package")
                .unwrap_or_else(|| json!(aisdk("@ai-sdk/google-vertex/anthropic")));
            if let Some(Value::Object(models)) = migrated.get_mut("models") {
                for model in models.values_mut() {
                    if let Value::Object(m) = model
                        && !m
                            .get("package")
                            .is_some_and(|p| p.as_str().is_some_and(|s| !s.is_empty()))
                    {
                        m.insert("package".into(), package.clone());
                    }
                }
            }
        }
        _ => {}
    }
    Value::Object(migrated)
}

//! Derivation of catalog models, routes and the Auto router model from the synced Copilot list.

use super::{AUTO, PROVIDER_ID, RemoteModel, Snapshot};
use crate::catalog::types::{
    Capabilities, Cost, CostCache, Limit, ModelInfo, ModelStatus, ModelTime, Variant, merge_overlay,
};
use crate::json::Object;
use indexmap::IndexMap;
use serde_json::{Value, json};

// ------------------------------------------------------------------------------------------------
// derive / build
// ------------------------------------------------------------------------------------------------

pub(super) fn variants(remote: &RemoteModel, messages: bool) -> Vec<Variant> {
    let efforts = remote.reasoning_effort.clone().unwrap_or_default();
    let variant = |id: &str, settings: Value| Variant {
        id: id.to_string(),
        settings: settings.as_object().cloned(),
        headers: None,
        body: None,
    };
    if !messages && !efforts.is_empty() {
        return efforts
            .iter()
            .map(|effort| {
                variant(effort, json!({"reasoningEffort": effort, "reasoningSummary": "auto", "include": ["reasoning.encrypted_content"]}))
            })
            .collect();
    }
    if !efforts.is_empty() && remote.adaptive_thinking == Some(true) {
        return efforts
            .iter()
            .map(|effort| variant(effort, json!({"thinking": {"type": "adaptive", "display": "summarized"}, "effort": effort})))
            .collect();
    }
    let Some(max) = remote.max_thinking_budget else {
        return vec![];
    };
    vec![
        variant(
            "max",
            json!({"thinking": {"type": "enabled", "budgetTokens": crate::json::num(max - 1.0)}}),
        ),
        variant(
            "high",
            json!({"thinking": {"type": "enabled", "budgetTokens": crate::json::num((max / 2.0).floor())}}),
        ),
    ]
}

/// The Copilot API that serves a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    Messages,
    Responses,
    Chat,
    Images,
}

/// `routeFor`: the endpoint, native package and base URL for the Copilot API that serves a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub endpoint: Endpoint,
    pub package: &'static str,
    pub base_url: String,
}

/// `routeFor(modelID, advertised, root)`: Copilot serves Anthropic Messages and OpenAI Images under `/v1` and its
/// other OpenAI APIs at the root.
pub fn route_for(model_id: &str, advertised: Option<Endpoint>, root: &str) -> Route {
    let endpoint = advertised.unwrap_or_else(|| fallback_endpoint(model_id));
    let package = match endpoint {
        Endpoint::Messages => "@opencode/ai/providers/anthropic",
        Endpoint::Responses => "@opencode/ai/providers/openai-compatible-responses",
        Endpoint::Chat => "@opencode/ai/providers/openai-compatible",
        Endpoint::Images => "@opencode/ai/providers/openai-compatible/images",
    };
    let base_url = if matches!(endpoint, Endpoint::Messages | Endpoint::Images) {
        format!("{root}/v1")
    } else {
        root.to_string()
    };
    Route {
        endpoint,
        package,
        base_url,
    }
}

/// `endpoint(supported_endpoints)`: Messages, then Responses, then Chat Completions.
pub(super) fn advertised(supported: Option<&[String]>) -> Option<Endpoint> {
    let has = |e: &str| supported.is_some_and(|s| s.iter().any(|x| x == e));
    if has("/v1/messages") {
        Some(Endpoint::Messages)
    } else if has("/responses") {
        Some(Endpoint::Responses)
    } else if has("/chat/completions") {
        Some(Endpoint::Chat)
    } else {
        None
    }
}

/// Without advertised endpoints, Copilot serves GPT-5 and later (except GPT-5 mini), Grok and MAI Code only on
/// `/responses`, and Gemini and the rest on `/chat/completions`.
fn fallback_endpoint(model_id: &str) -> Endpoint {
    let major = model_id.strip_prefix("gpt-").map(|rest| {
        rest.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    });
    if let Some(major) = major.filter(|m| !m.is_empty())
        && major.parse::<f64>().is_ok_and(|n| n >= 5.0)
        && !model_id.starts_with("gpt-5-mini")
    {
        return Endpoint::Responses;
    }
    if model_id.starts_with("grok-") || model_id.starts_with("mai-code-") {
        return Endpoint::Responses;
    }
    Endpoint::Chat
}

/// `autoModel`: Copilot's Auto model when the account has an Auto pool (models with `billing.auto_discount`).
/// Any pool model may serve a session, so it shows the smallest window.
pub fn auto_model(base_url: &str, remote: &Snapshot) -> Option<ModelInfo> {
    let pool: Vec<&RemoteModel> = remote
        .values()
        .filter(|m| super::is_chat(m))
        .filter(|m| m.auto_discount.is_some())
        .collect();
    if pool.is_empty() {
        return None;
    }
    let route = route_for(AUTO, Some(Endpoint::Chat), base_url);
    let min = |values: &mut dyn Iterator<Item = f64>| values.fold(f64::INFINITY, f64::min);
    let mut model = ModelInfo::default_for(PROVIDER_ID, AUTO);
    model.name = "Auto".into();
    model.package = Some(route.package.into());
    model.settings = json!({"baseURL": route.base_url}).as_object().cloned();
    model.capabilities = Capabilities {
        tools: true,
        freeform: None,
        updates: None,
        input: vec!["text".into(), "image".into()],
        output: vec!["text".into()],
        temperature: None,
        top_p: None,
        top_k: None,
    };
    model.limit = Limit {
        context: min(&mut pool.iter().map(|m| {
            m.max_context_window_tokens
                .or(m.max_prompt_tokens)
                .unwrap_or_default()
        })) as i64,
        input: Some(min(&mut pool.iter().map(|m| m.max_prompt_tokens.unwrap_or_default())) as i64),
        output: min(&mut pool.iter().map(|m| m.max_output_tokens.unwrap_or_default())) as i64,
    };
    Some(model)
}

/// `build`: a catalog model from a remote entry, keeping a source template's identity and overlays.
pub fn build(
    id: &str,
    remote: &RemoteModel,
    base_url: &str,
    previous: Option<&ModelInfo>,
) -> ModelInfo {
    let route = route_for(
        &remote.id,
        advertised(remote.supported_endpoints.as_deref()),
        base_url,
    );
    let messages = route.endpoint == Endpoint::Messages;
    let vision = remote.vision.unwrap_or(false);
    let media = remote.vision_media_types.as_deref().unwrap_or_default();
    let image = vision || media.iter().any(|m| m.starts_with("image/"));
    let pdf = vision
        && remote
            .vision_media_types
            .as_ref()
            .is_some_and(|m| m.iter().any(|x| x == "application/pdf"));
    let mut input = vec!["text".to_string()];
    if image {
        input.push("image".into());
    }
    if pdf {
        input.push("pdf".into());
    }
    let prices = remote.prices.as_ref();
    // Copilot reports AIC per billing batch; the catalog stores USD per million tokens.
    let usd_per_million = match prices {
        Some(p) if p.batch_size > 0.0 => 10_000.0 / p.batch_size,
        _ => 0.0,
    };
    let prefix = format!("{}-", remote.id);
    let version = remote
        .version
        .strip_prefix(&prefix)
        .unwrap_or(&remote.version);
    let previous_released = previous
        .map(|p| p.time.released)
        .filter(|r| *r != 0.0 && !r.is_nan());
    let released = previous_released
        .or_else(|| crate::js_date::parse(version))
        .unwrap_or(0.0);
    let mut overlay = Object::new();
    overlay.insert("baseURL".into(), json!(route.base_url));
    let mut model = ModelInfo::default_for(PROVIDER_ID, id);
    model.id = id.to_string();
    model.model_id = remote.id.clone();
    model.provider_id = PROVIDER_ID.to_string();
    model.family = Some(
        previous
            .and_then(|p| p.family.clone())
            .unwrap_or_else(|| remote.family.clone()),
    );
    model.name = previous
        .map(|p| p.name.clone())
        .unwrap_or_else(|| remote.name.clone());
    model.package = Some(route.package.into());
    model.settings = merge_overlay(previous.and_then(|p| p.settings.as_ref()), Some(&overlay));
    model.headers = previous.and_then(|p| p.headers.clone());
    model.body = previous.and_then(|p| p.body.clone());
    model.capabilities = Capabilities {
        tools: remote.tool_calls.unwrap_or(false),
        freeform: None,
        updates: None,
        input,
        output: vec!["text".into()],
        temperature: None,
        top_p: None,
        top_k: None,
    };
    model.variants = variants(remote, messages);
    model.time = ModelTime {
        released: if released.is_finite() { released } else { 0.0 },
    };
    model.cost = vec![Cost {
        tier: None,
        input: prices.map(|p| p.input_price).unwrap_or(0.0) * usd_per_million,
        output: prices.map(|p| p.output_price).unwrap_or(0.0) * usd_per_million,
        cache: CostCache {
            read: prices
                .and_then(|p| p.cache_read_price.or(p.cache_price))
                .unwrap_or(0.0)
                * usd_per_million,
            write: 0.0,
        },
    }];
    model.status = ModelStatus::Active;
    if !super::is_chat(remote) {
        let route = route_for(&remote.id, Some(Endpoint::Images), base_url);
        let prompt = remote.max_prompt_tokens;
        let edits = remote
            .supported_endpoints
            .as_deref()
            .is_some_and(|e| e.iter().any(|x| x == "/v1/images/edits"));
        let mut overlay = Object::new();
        overlay.insert("baseURL".into(), json!(route.base_url));
        model.kind = Some("image".into());
        model.package = Some(route.package.into());
        model.settings = merge_overlay(previous.and_then(|p| p.settings.as_ref()), Some(&overlay));
        model.capabilities = Capabilities {
            tools: false,
            freeform: None,
            updates: None,
            input: if edits {
                vec!["text".into(), "image".into()]
            } else {
                vec!["text".into()]
            },
            output: vec!["image".into()],
            temperature: None,
            top_p: None,
            top_k: None,
        };
        model.variants = vec![];
        // Copilot sets model_picker_enabled: false on image models to keep them out of the chat picker;
        // non-chat models are isolated by type/kind and filtered by enabled (#72762).
        model.enabled = true;
        model.limit = Limit {
            context: remote
                .max_context_window_tokens
                .or(prompt)
                .unwrap_or_default() as i64,
            input: prompt.map(|p| p as i64),
            output: remote.max_output_tokens.unwrap_or_default() as i64,
        };
        return model;
    }
    model.enabled = remote.model_picker_enabled;
    let prompt = remote.max_prompt_tokens.unwrap_or_default();
    model.limit = Limit {
        context: remote.max_context_window_tokens.unwrap_or(prompt) as i64,
        input: Some(prompt as i64),
        output: remote.max_output_tokens.unwrap_or_default() as i64,
    };
    model
}

/// `derive`: remote facts over the source templates. Templates whose API model is gone are dropped,
/// the rest keep their position; remote models without a template are appended.
pub fn derive(base_url: &str, remote: &Snapshot, existing: &[ModelInfo]) -> Vec<ModelInfo> {
    let mut result: IndexMap<String, ModelInfo> = IndexMap::new();
    for model in existing {
        result.insert(model.id.clone(), model.clone());
    }
    let ids: Vec<String> = result.keys().cloned().collect();
    for id in ids {
        let template = result[&id].clone();
        match remote.get(&template.model_id) {
            None => {
                result.shift_remove(&id);
            }
            Some(current) => {
                result.insert(id.clone(), build(&id, current, base_url, Some(&template)));
            }
        }
    }
    for (id, model) in remote {
        if result.contains_key(id) {
            continue;
        }
        result.insert(id.clone(), build(id, model, base_url, None));
    }
    result.into_values().collect()
}

//! Probing local servers (LM Studio, Ollama, vLLM) and decoding their model lists.

use oc_ai::catalog::local::{Kind, LocalModel, Source};
use serde_json::{Map, Value};

use super::TIMEOUT;

pub(super) fn index(kind: Kind) -> usize {
    Kind::ALL.iter().position(|k| *k == kind).unwrap_or(0)
}

// ------------------------------------------------------------------------------------------------ response schemas

/// The subset of Effect Schema the plugins decode their answers with: excess keys are dropped, optional keys may be
/// absent but not `null`, integers are safe integers.
#[derive(Debug, Clone)]
pub(super) enum Schema {
    Str,
    Int,
    Bool,
    NullOr(Box<Schema>),
    Array(Box<Schema>),
    /// `(key, schema, optional)`.
    Struct(Vec<(&'static str, Schema, bool)>),
    /// `Record(String, Unknown)`.
    Record,
}

pub(super) fn decode(schema: &Schema, value: &Value) -> Result<Value, String> {
    let fail = |expected: &str| Err(format!("Expected {expected}, got {value}"));
    match schema {
        Schema::Str => value
            .as_str()
            .map(|_| value.clone())
            .map_or_else(|| fail("string"), Ok),
        Schema::Bool => value
            .as_bool()
            .map(|_| value.clone())
            .map_or_else(|| fail("boolean"), Ok),
        Schema::Int => match value.as_f64() {
            Some(n) if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 => Ok(value.clone()),
            _ => fail("an integer"),
        },
        Schema::NullOr(inner) => {
            if value.is_null() {
                Ok(Value::Null)
            } else {
                decode(inner, value)
            }
        }
        Schema::Array(inner) => match value.as_array() {
            Some(items) => items
                .iter()
                .map(|item| decode(inner, item))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            None => fail("array"),
        },
        Schema::Struct(fields) => {
            let Some(object) = value.as_object() else {
                return fail("object");
            };
            let mut out = Map::new();
            for (key, field, optional) in fields {
                match object.get(*key) {
                    None if *optional => {}
                    None => return Err(format!("Missing key {key}")),
                    Some(v) => {
                        out.insert(
                            key.to_string(),
                            decode(field, v).map_err(|e| format!("{key}: {e}"))?,
                        );
                    }
                }
            }
            Ok(Value::Object(out))
        }
        Schema::Record => value
            .as_object()
            .map(|_| value.clone())
            .map_or_else(|| fail("object"), Ok),
    }
}

pub(super) fn strings() -> Schema {
    Schema::Array(Box::new(Schema::Str))
}

pub(super) fn lmstudio_response() -> Schema {
    use Schema::*;
    Struct(vec![(
        "models",
        Array(Box::new(Struct(vec![
            ("type", Str, false),
            ("key", Str, false),
            ("display_name", Str, false),
            ("architecture", NullOr(Box::new(Str)), true),
            (
                "loaded_instances",
                Array(Box::new(Struct(vec![(
                    "config",
                    Struct(vec![("context_length", Int, false)]),
                    false,
                )]))),
                false,
            ),
            // Null for decision models whose context is unknown.
            ("max_context_length", NullOr(Box::new(Int)), false),
            (
                "capabilities",
                Struct(vec![
                    ("vision", Bool, false),
                    ("trained_for_tool_use", Bool, false),
                ]),
                true,
            ),
            ("has_vision_adapter", Bool, true),
        ]))),
        false,
    )])
}

pub(super) fn ollama_details() -> Schema {
    use Schema::*;
    Struct(vec![
        ("parent_model", Str, true),
        ("format", Str, false),
        ("family", Str, false),
        ("families", strings(), true),
        ("parameter_size", Str, false),
        ("quantization_level", Str, false),
    ])
}

pub(super) fn ollama_tags() -> Schema {
    use Schema::*;
    Struct(vec![(
        "models",
        Array(Box::new(Struct(vec![
            ("name", Str, false),
            ("model", Str, false),
            ("remote_model", Str, true),
            ("remote_host", Str, true),
            ("modified_at", Str, false),
            ("size", Int, false),
            ("digest", Str, false),
            ("details", ollama_details(), false),
        ]))),
        false,
    )])
}

pub(super) fn ollama_show() -> Schema {
    use Schema::*;
    Struct(vec![
        ("parameters", Str, true),
        ("license", Str, true),
        ("modified_at", Str, true),
        ("details", ollama_details(), true),
        ("template", Str, true),
        ("capabilities", strings(), true),
        ("model_info", Record, true),
    ])
}

pub(super) fn vllm_response() -> Schema {
    use Schema::*;
    Struct(vec![(
        "data",
        Array(Box::new(Struct(vec![
            ("id", Str, false),
            ("owned_by", Str, false),
            ("max_model_len", NullOr(Box::new(Int)), false),
        ]))),
        false,
    )])
}

pub(super) fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn has(list: Option<&Value>, item: &str) -> Option<bool> {
    list.and_then(Value::as_array)
        .map(|l| l.iter().any(|v| v.as_str() == Some(item)))
}

/// `model(item)` of each plugin.
pub(super) fn model(kind: Kind, item: &Value) -> LocalModel {
    match kind {
        Kind::LmStudio => {
            let instances = item["loaded_instances"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let context = if instances.is_empty() {
                item["max_context_length"].as_f64()
            } else {
                instances
                    .iter()
                    .filter_map(|i| i["config"]["context_length"].as_f64())
                    .reduce(f64::min)
            };
            let key = str_of(item, "key");
            let display = str_of(item, "display_name");
            LocalModel {
                id: key.to_string(),
                name: Some(if display.is_empty() { key } else { display }.to_string()),
                family: item
                    .get("architecture")
                    .and_then(Value::as_str)
                    .map(String::from),
                tools: item
                    .get("capabilities")
                    .and_then(|c| c["trained_for_tool_use"].as_bool()),
                vision: item
                    .get("capabilities")
                    .and_then(|c| c["vision"].as_bool())
                    .or_else(|| item.get("has_vision_adapter").and_then(Value::as_bool)),
                context,
                decision: str_of(item, "type") == "decision",
            }
        }
        Kind::Ollama => {
            let id = str_of(item, "model");
            let name = str_of(item, "name");
            let show = &item["show"];
            let show_family = show
                .get("details")
                .map(|d| str_of(d, "family"))
                .unwrap_or_default();
            let family = if show_family.is_empty() {
                str_of(&item["details"], "family")
            } else {
                show_family
            };
            let context = show
                .get("model_info")
                .and_then(Value::as_object)
                .and_then(|info| {
                    info.iter().find_map(|(k, v)| {
                        (k.ends_with(".context_length") && v.as_f64().is_some_and(|n| n > 0.0))
                            .then(|| v.as_f64())
                            .flatten()
                    })
                });
            LocalModel {
                id: id.to_string(),
                name: Some(if name.is_empty() { id } else { name }.to_string()),
                family: Some(family.to_string()),
                tools: has(show.get("capabilities"), "tools"),
                vision: has(show.get("capabilities"), "vision"),
                context,
                decision: false,
            }
        }
        Kind::Vllm => LocalModel {
            id: str_of(item, "id").to_string(),
            context: item["max_model_len"].as_f64(),
            ..Default::default()
        },
    }
}

pub(super) fn sort_by_key(items: &mut [Value], key: &str) {
    items.sort_by(|a, b| oc_schema::collate::locale_compare(str_of(a, key), str_of(b, key)));
}

// ------------------------------------------------------------------------------------------------ discovery client

/// `createClient(http, root, apiKey, endpoint)`.
pub(super) struct Client<'a> {
    pub(super) http: &'a reqwest::Client,
    pub(super) source: &'a Source,
    /// The key sent (the active connection's, else the configured one).
    pub(super) api_key: Option<&'a str>,
}

impl Client<'_> {
    pub(super) fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder, String> {
        let url = self
            .source
            .endpoint(path)
            .ok_or_else(|| "no endpoint".to_string())?;
        let mut request = self
            .http
            .request(method, url)
            .header("accept", "application/json");
        if let Some(key) = self.api_key.filter(|k| !k.is_empty()) {
            request = request.header("authorization", format!("Bearer {key}"));
        }
        for (name, value) in oc_util::trace::headers() {
            request = request.header(name, value);
        }
        Ok(request)
    }

    pub(super) async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<bytes::Bytes, String> {
        let exchange = async {
            let response = request.send().await.map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "StatusCode: non 2xx status code ({})",
                    response.status().as_u16()
                ));
            }
            response.bytes().await.map_err(|e| e.to_string())
        };
        tokio::time::timeout(TIMEOUT, exchange)
            .await
            .map_err(|_| "TimeoutError".to_string())?
    }

    pub(super) async fn get(&self, path: &str) -> Result<(), String> {
        self.send(self.request(reqwest::Method::GET, path)?)
            .await
            .map(|_| ())
    }

    pub(super) async fn get_json(&self, path: &str, schema: &Schema) -> Result<Value, String> {
        let body = self.send(self.request(reqwest::Method::GET, path)?).await?;
        decode(
            schema,
            &serde_json::from_slice(&body).map_err(|e| e.to_string())?,
        )
    }

    pub(super) async fn post_json(
        &self,
        path: &str,
        body: Value,
        schema: &Schema,
    ) -> Result<Value, String> {
        let request = self
            .request(reqwest::Method::POST, path)?
            .header("content-type", "application/json")
            .body(body.to_string());
        let body = self.send(request).await?;
        decode(
            schema,
            &serde_json::from_slice(&body).map_err(|e| e.to_string())?,
        )
    }
}

/// LM Studio: the `llm` and `decision` models with a key, by key.
pub(super) async fn lmstudio(client: &Client<'_>) -> Result<Vec<Value>, String> {
    let response = client
        .get_json("/api/v1/models", &lmstudio_response())
        .await?;
    let mut models: Vec<Value> = response["models"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| matches!(str_of(m, "type"), "llm" | "decision") && !str_of(m, "key").is_empty())
        .collect();
    sort_by_key(&mut models, "key");
    Ok(models)
}

/// vLLM: once `/health` answers, the models it owns, by id.
pub(super) async fn vllm(client: &Client<'_>) -> Result<Vec<Value>, String> {
    client.get("/health").await?;
    let response = client.get_json("/v1/models", &vllm_response()).await?;
    let mut models: Vec<Value> = response["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| str_of(m, "owned_by") == "vllm" && !str_of(m, "id").is_empty())
        .collect();
    sort_by_key(&mut models, "id");
    Ok(models)
}

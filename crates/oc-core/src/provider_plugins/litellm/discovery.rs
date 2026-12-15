//! LiteLLM model discovery (`fetchModels` + `group`, `litellm.ts`).

use std::time::Duration;

use indexmap::IndexMap;
use oc_ai::catalog::litellm::DiscoveredModel;
use oc_ai::catalog::types::{Cost, CostCache};
use serde::Deserialize;
use serde_json::Value;

use crate::shared_cache::LoadError;

#[derive(Debug, Deserialize)]
struct Deployment {
    model_name: String,
    #[serde(default)]
    litellm_params: Option<Option<Params>>,
    #[serde(default)]
    model_info: Option<Option<Info>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Params {
    #[serde(default)]
    model: Option<Option<String>>,
}

/// `Count`/`Supports` in the upstream schema are optional-nullable numbers/booleans.
type Count = Option<Option<f64>>;
type Supports = Option<Option<bool>>;

#[derive(Debug, Clone, Default, Deserialize)]
struct Info {
    #[serde(default)]
    mode: Option<Option<String>>,
    #[serde(default)]
    max_input_tokens: Count,
    #[serde(default)]
    max_output_tokens: Count,
    #[serde(default)]
    supports_function_calling: Supports,
    #[serde(default)]
    supports_vision: Supports,
    #[serde(default)]
    supports_pdf_input: Supports,
    #[serde(default)]
    supports_reasoning: Supports,
    #[serde(default)]
    input_cost_per_token: Count,
    #[serde(default)]
    output_cost_per_token: Count,
    #[serde(default)]
    cache_read_input_token_cost: Count,
    #[serde(default)]
    cache_creation_input_token_cost: Count,
}

impl Info {
    fn mode(&self) -> Option<&str> {
        self.mode.as_ref().and_then(|m| m.as_deref())
    }
    fn count(field: &Count) -> Option<f64> {
        field.flatten()
    }
    fn supports(field: &Supports) -> Option<bool> {
        field.flatten()
    }
}

#[derive(Debug, Deserialize)]
struct Listed {
    id: String,
    #[serde(default)]
    mode: Option<Option<String>>,
    #[serde(default)]
    max_input_tokens: Count,
    #[serde(default)]
    max_output_tokens: Count,
}

fn least(values: impl Iterator<Item = Option<f64>>) -> Option<i64> {
    values
        .filter_map(|v| v.filter(|n| *n > 0.0))
        .reduce(f64::min)
        .map(|n| n.floor() as i64)
}

/// Per-token price to USD per million, noise-rounded (`price`).
fn price(per_token: f64) -> f64 {
    (per_token * 1e12).round() / 1e6
}

/// One model name can be several deployments that LiteLLM balances
/// between, so a request may reach any of them: the model gets the
/// smallest limits and only the capabilities all of them report.
fn group(deployments: Vec<Deployment>) -> Vec<DiscoveredModel> {
    let mut grouped: IndexMap<String, Vec<Deployment>> = IndexMap::new();
    for deployment in deployments {
        grouped
            .entry(deployment.model_name.clone())
            .or_default()
            .push(deployment);
    }
    let mut out = Vec::new();
    for (id, items) in grouped {
        let infos: Vec<Info> = items
            .iter()
            .map(|item| item.model_info.clone().flatten().unwrap_or_default())
            .collect();
        let chat = |mode: Option<&str>| {
            mode.is_none() || mode == Some("chat") || mode == Some("responses")
        };
        if !infos.iter().all(|info| chat(info.mode())) {
            continue;
        }
        let all =
            |f: &dyn Fn(&Info) -> Option<bool>| infos.iter().all(|info| f(info) == Some(true));
        let first = &infos[0];
        let first_model = items[0]
            .litellm_params
            .clone()
            .flatten()
            .and_then(|params| params.model.flatten())
            .unwrap_or_else(|| id.clone());
        let cost = match (
            Info::count(&first.input_cost_per_token),
            Info::count(&first.output_cost_per_token),
        ) {
            (Some(input), Some(output)) => Some(Cost {
                tier: None,
                input: price(input),
                output: price(output),
                cache: CostCache {
                    read: price(Info::count(&first.cache_read_input_token_cost).unwrap_or(input)),
                    write: price(
                        Info::count(&first.cache_creation_input_token_cost).unwrap_or(input),
                    ),
                },
            }),
            _ => None,
        };
        out.push(DiscoveredModel {
            id: id.clone(),
            claude: first_model.to_lowercase().contains("claude"),
            context: least(infos.iter().map(|i| Info::count(&i.max_input_tokens))),
            output: least(infos.iter().map(|i| Info::count(&i.max_output_tokens))),
            tools: all(&|info| Info::supports(&info.supports_function_calling)),
            vision: all(&|info| Info::supports(&info.supports_vision)),
            pdf: all(&|info| Info::supports(&info.supports_pdf_input)),
            reasoning: all(&|info| Info::supports(&info.supports_reasoning)),
            cost,
        });
    }
    out
}

async fn get_json(
    http: &reqwest::Client,
    root: &str,
    path: &str,
    api_key: Option<&str>,
    headers: &IndexMap<String, String>,
    user_agent: &str,
) -> Result<Value, LoadError> {
    let mut request = http
        .get(format!("{root}{path}"))
        .header("Accept", "application/json")
        .header("User-Agent", user_agent)
        .timeout(Duration::from_secs(15));
    // Like a chat request: the provider's headers, then the key's
    // Authorization over them.
    for (k, v) in headers {
        request = request.header(k, v);
    }
    if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|e| LoadError::request(&e))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(LoadError::status(status));
    }
    response
        .json()
        .await
        .map_err(|e| LoadError::new(e.to_string(), false))
}

fn envelope_data(body: &Value) -> Result<&Vec<Value>, LoadError> {
    body.get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| LoadError::new("LiteLLM model list has no data array", false))
}

/// Discover models from `{root}/v1/model/info`, falling back to
/// `{root}/v1/models` for gateways and inference-only keys.
pub async fn fetch_models(
    http: &reqwest::Client,
    root: &str,
    api_key: Option<&str>,
    headers: &IndexMap<String, String>,
    user_agent: &str,
) -> Result<Vec<DiscoveredModel>, LoadError> {
    let listed = |http: reqwest::Client,
                  root: String,
                  api_key: Option<String>,
                  headers: IndexMap<String, String>,
                  user_agent: String| async move {
        let body = get_json(
            &http,
            &root,
            "/v1/models",
            api_key.as_deref(),
            &headers,
            &user_agent,
        )
        .await?;
        let data = envelope_data(&body)?;
        let deployments = data
            .iter()
            .filter_map(|raw| serde_json::from_value::<Listed>(raw.clone()).ok())
            .map(|item| Deployment {
                model_name: item.id,
                litellm_params: None,
                model_info: Some(Some(Info {
                    mode: item.mode,
                    max_input_tokens: item.max_input_tokens,
                    max_output_tokens: item.max_output_tokens,
                    ..Default::default()
                })),
            })
            .collect();
        Ok::<Vec<DiscoveredModel>, LoadError>(group(deployments))
    };
    let primary = get_json(http, root, "/v1/model/info", api_key, headers, user_agent).await;
    match primary {
        Ok(body) => {
            let data = envelope_data(&body)?;
            let deployments: Vec<Deployment> = data
                .iter()
                .filter_map(|raw| serde_json::from_value::<Deployment>(raw.clone()).ok())
                .collect();
            // A gateway in front of the proxy may answer every path with a
            // plain model list.
            if deployments.is_empty() && !data.is_empty() {
                let api_key = api_key.map(str::to_string);
                return listed(
                    http.clone(),
                    root.to_string(),
                    api_key,
                    headers.clone(),
                    user_agent.to_string(),
                )
                .await;
            }
            Ok(group(deployments))
        }
        // A key limited to inference routes can't read model info, but its
        // model list still names what it can call. An unreachable proxy
        // fails both, so transient failures propagate to the cache retries.
        Err(error) if !error.transient => {
            let api_key = api_key.map(str::to_string);
            listed(
                http.clone(),
                root.to_string(),
                api_key,
                headers.clone(),
                user_agent.to_string(),
            )
            .await
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn deploy(v: Value) -> Deployment {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn group_merges_deployments_and_drops_non_chat_modes() {
        let items = group(vec![
            deploy(json!({
                "model_name": "claude-sonnet-4-5",
                "litellm_params": {"model": "anthropic/claude-sonnet-4-5"},
                "model_info": {
                    "mode": "chat",
                    "max_input_tokens": 200000,
                    "max_output_tokens": 64000,
                    "supports_function_calling": true,
                    "supports_vision": true,
                    "supports_pdf_input": true,
                    "supports_reasoning": true,
                    "input_cost_per_token": 0.000003,
                    "output_cost_per_token": 0.000015,
                    "cache_read_input_token_cost": 0.0000003,
                    "cache_creation_input_token_cost": 0.00000375
                }
            })),
            deploy(json!({
                "model_name": "claude-sonnet-4-5",
                "model_info": {
                    "mode": "chat",
                    "max_input_tokens": 100000,
                    "supports_function_calling": true,
                    "supports_vision": false
                }
            })),
            deploy(json!({
                "model_name": "text-embedding-3",
                "model_info": {"mode": "embedding"}
            })),
        ]);
        assert_eq!(items.len(), 1);
        let model = &items[0];
        assert!(model.claude);
        assert_eq!(model.context, Some(100_000));
        assert_eq!(model.output, Some(64_000));
        assert!(model.tools);
        assert!(!model.vision);
        assert!(!model.pdf);
        assert!(!model.reasoning);
        let cost = model.cost.as_ref().unwrap();
        assert_eq!(cost.input, 3.0);
        assert_eq!(cost.output, 15.0);
        assert_eq!(cost.cache.read, 0.3);
        assert_eq!(cost.cache.write, 3.75);
    }

    #[test]
    fn group_bare_custom_model_has_no_caps_or_cost() {
        let items = group(vec![deploy(json!({"model_name": "my-proxy-model"}))]);
        assert_eq!(items.len(), 1);
        let model = &items[0];
        assert!(!model.claude);
        assert_eq!(model.context, None);
        assert!(!model.tools);
        assert!(model.cost.is_none());
    }
}

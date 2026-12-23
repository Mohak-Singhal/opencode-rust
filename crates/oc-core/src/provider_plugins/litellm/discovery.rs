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
    model: Option<Option<String>>,
    #[serde(default)]
    base_model: Option<Option<String>>,
    #[serde(default)]
    litellm_params: Option<Option<Params>>,
    #[serde(default)]
    model_info: Option<Option<Info>>,
}

#[derive(Debug, Clone, Deserialize)]
struct Params {
    #[serde(default)]
    model: Option<Option<String>>,
    #[serde(default)]
    base_model: Option<Option<String>>,
}

/// `Count`/`Supports` in the upstream schema are optional-nullable numbers/booleans.
type Count = Option<Option<f64>>;
type Supports = Option<Option<bool>>;

#[derive(Debug, Clone, Default, Deserialize)]
struct Info {
    #[serde(default)]
    mode: Option<Option<String>>,
    #[serde(default)]
    base_model: Option<Option<String>>,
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
    reasoning_effort_levels: Option<Option<Vec<String>>>,
    #[serde(default)]
    default_reasoning_effort: Option<Option<String>>,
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
    model: Option<Option<String>>,
    #[serde(default)]
    base_model: Option<Option<String>>,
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
    group_with_plain(deployments, false)
}

fn group_with_plain(deployments: Vec<Deployment>, plain: bool) -> Vec<DiscoveredModel> {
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
        let all = |f: &dyn Fn(&Info) -> Option<bool>| {
            let reported: Vec<bool> = infos.iter().filter_map(f).collect();
            if reported.is_empty() {
                None
            } else {
                Some(reported.len() == infos.len() && reported.iter().all(|value| *value))
            }
        };
        let first = &infos[0];
        let first_model = items[0]
            .litellm_params
            .clone()
            .flatten()
            .and_then(|params| params.model.flatten())
            .unwrap_or_else(|| id.clone());
        let upstream = items[0]
            .litellm_params
            .clone()
            .flatten()
            .and_then(|params| params.model.flatten());
        let mut targets = Vec::new();
        for target in items.iter().flat_map(|item| {
            [
                item.model.clone().flatten(),
                item.base_model.clone().flatten(),
                item.litellm_params
                    .clone()
                    .flatten()
                    .and_then(|params| params.model.flatten()),
                item.litellm_params
                    .clone()
                    .flatten()
                    .and_then(|params| params.base_model.flatten()),
                item.model_info
                    .clone()
                    .flatten()
                    .and_then(|info| info.base_model.flatten()),
            ]
        }) {
            if let Some(target) = target.filter(|target| !target.is_empty())
                && !targets.contains(&target)
            {
                targets.push(target);
            }
        }
        let vision = all(&|info| Info::supports(&info.supports_vision));
        let pdf = all(&|info| Info::supports(&info.supports_pdf_input));
        let modalities = if vision.is_none() && pdf.is_none() {
            None
        } else {
            Some(
                vec![
                    Some("text".to_string()),
                    if vision == Some(true) {
                        Some("image".to_string())
                    } else {
                        None
                    },
                    if pdf == Some(true) {
                        Some("pdf".to_string())
                    } else {
                        None
                    },
                ]
                .into_iter()
                .flatten()
                .collect(),
            )
        };
        let effort_lists: Vec<&Vec<String>> = infos
            .iter()
            .filter_map(|info| info.reasoning_effort_levels.as_ref()?.as_ref())
            .collect();
        let efforts = if effort_lists.is_empty() {
            None
        } else if effort_lists.len() != infos.len() {
            Some(vec![])
        } else {
            let first = effort_lists[0];
            Some(
                first
                    .iter()
                    .filter(|effort| {
                        effort.as_str() != "default"
                            && effort_lists.iter().all(|levels| levels.contains(effort))
                    })
                    .cloned()
                    .collect(),
            )
        };
        let default_efforts: Vec<Option<&str>> = infos
            .iter()
            .map(|info| {
                info.default_reasoning_effort
                    .as_ref()
                    .and_then(|value| value.as_deref())
            })
            .collect();
        let default_effort = default_efforts
            .first()
            .copied()
            .flatten()
            .filter(|default| {
                default_efforts.iter().all(|value| *value == Some(*default))
                    && efforts
                        .as_ref()
                        .is_none_or(|values| values.iter().any(|value| value == default))
            })
            .map(str::to_string);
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
            upstream,
            targets,
            plain,
            chat: Some(true),
            claude: first_model.to_lowercase().contains("claude"),
            context: least(infos.iter().map(|i| Info::count(&i.max_input_tokens))),
            output: least(infos.iter().map(|i| Info::count(&i.max_output_tokens))),
            modalities,
            tools: all(&|info| Info::supports(&info.supports_function_calling)),
            reasoning: all(&|info| Info::supports(&info.supports_reasoning)),
            efforts,
            default_effort,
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
                model: item.model,
                base_model: item.base_model,
                litellm_params: None,
                model_info: Some(Some(Info {
                    mode: item.mode,
                    max_input_tokens: item.max_input_tokens,
                    max_output_tokens: item.max_output_tokens,
                    ..Default::default()
                })),
            })
            .collect();
        Ok::<Vec<DiscoveredModel>, LoadError>(group_with_plain(deployments, true))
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
        assert_eq!(
            model.upstream.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert_eq!(model.targets, ["anthropic/claude-sonnet-4-5"]);
        assert_eq!(
            model
                .modalities
                .as_ref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["text"]
        );
        assert_eq!(model.tools, Some(true));
        assert_eq!(model.reasoning, Some(false));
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
        assert_eq!(model.tools, None);
        assert_eq!(model.modalities, None);
        assert_eq!(model.reasoning, None);
        assert!(model.cost.is_none());
    }

    #[test]
    fn group_preserves_declared_reasoning_efforts_and_default() {
        let items = group(vec![deploy(json!({
            "model_name": "proxy-model",
            "litellm_params": {"model": "openai/gpt-5"},
            "model_info": {
                "mode": "responses",
                "supports_reasoning": true,
                "reasoning_effort_levels": ["low", "medium", "high", "default"],
                "default_reasoning_effort": "medium"
            }
        }))]);
        let model = &items[0];
        assert_eq!(model.upstream.as_deref(), Some("openai/gpt-5"));
        assert_eq!(
            model
                .efforts
                .as_ref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["low", "medium", "high"]
        );
        assert_eq!(model.default_effort.as_deref(), Some("medium"));
        assert_eq!(model.reasoning, Some(true));
    }

    #[test]
    fn group_collects_all_unique_gateway_targets() {
        let items = group(vec![deploy(json!({
            "model_name": "proxy-model",
            "model": "top-level-model",
            "base_model": "top-level-base",
            "litellm_params": {
                "model": "openai/gpt-5",
                "base_model": "params-base"
            },
            "model_info": {
                "base_model": "info-base"
            }
        }))]);
        assert_eq!(
            items[0].targets,
            [
                "top-level-model",
                "top-level-base",
                "openai/gpt-5",
                "params-base",
                "info-base"
            ]
        );
    }

    #[test]
    fn plain_list_fallback_is_marked_without_inventing_capabilities() {
        let items = group_with_plain(
            vec![deploy(json!({
                "model_name": "proxy-model",
                "model": "openai/gpt-5",
                "model_info": {"mode": "responses"}
            }))],
            true,
        );
        assert!(items[0].plain);
        assert_eq!(items[0].targets, ["openai/gpt-5"]);
        assert_eq!(items[0].modalities, None);
        assert_eq!(items[0].tools, None);
        assert_eq!(items[0].reasoning, None);
    }
}

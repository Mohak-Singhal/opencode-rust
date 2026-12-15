//! `protocols/system-one.ts`: the System One decision API (TypeSafe, OpenRouter, DigitalOcean, OpenCode Zen,
//! Baseten), plus `protocols/cloudflare-run-decisions.ts`, which wraps the same body for Cloudflare's `/ai/run`.

mod encode;

use super::{
    DecisionProtocol, DecisionRequest, DecisionResponse, DecisionRoute, DecisionUsage, identity,
};
use crate::error::AIError;
use crate::json::Object;
use crate::route::media::{MediaEndpoint, MediaResponse, total_tokens};
pub use encode::encode_body;
pub(crate) use encode::encode_questions;
use encode::key_of;
use serde_json::{Value, json};
use std::sync::Arc;

pub const DEFAULT_PATH: &str = "/systemone";
pub const DEFAULT_BASE_URL: &str = "https://api.typesafe.ai/v1";

const ID: &str = "system-one";
const NAME: &str = "System One";

/// Where media goes in the body: `assets` (TypeSafe's assets map, referenced from the state), `state` (items inside
/// a state list), `root` (one top-level list per kind) or Baseten's `state.messages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaInput {
    Assets,
    State,
    Root,
    StateMessages,
}

impl MediaInput {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "assets" => Some(Self::Assets),
            "state" => Some(Self::State),
            "root" => Some(Self::Root),
            "state.messages" => Some(Self::StateMessages),
            _ => None,
        }
    }
}

fn probability(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|p| (0.0..=1.0).contains(p))
}

/// The System One `Answer` schema.
pub(crate) fn valid_answer(answer: &Value) -> bool {
    let Some(a) = answer.as_object() else {
        return false;
    };
    let probs = || {
        a.get("probabilities")
            .and_then(Value::as_object)
            .is_some_and(|p| p.values().all(|v| probability(Some(v)).is_some()))
    };
    match a.get("type").and_then(Value::as_str) {
        Some("noul") => probability(a.get("noul")).is_some(),
        Some("choice") => {
            a.get("choice").is_some_and(Value::is_string)
                && probs()
                && probability(a.get("confidence")).is_some()
        }
        Some("score") => {
            a.get("score").is_some_and(Value::is_number)
                && probs()
                && probability(a.get("confidence")).is_some()
        }
        // OpenRouter's and OpenCode Zen's answer for a question the upstream model declined.
        Some("refusal") => a.get("message").is_none_or(Value::is_string),
        _ => false,
    }
}

/// Decode the System One `Response` schema; `None` when it does not match.
fn valid_response(value: &Value) -> bool {
    let Some(o) = value.as_object() else {
        return false;
    };
    if !o.get("model").is_some_and(Value::is_string) {
        return false;
    }
    let Some(answers) = o.get("answers").and_then(Value::as_object) else {
        return false;
    };
    let answers_ok = answers.values().all(valid_answer);
    let usage_ok = o.get("usage").is_none_or(|u| {
        u.as_object().is_some_and(|u| {
            ["input_tokens", "output_tokens", "cost"]
                .iter()
                .all(|k| u.get(*k).is_none_or(Value::is_number))
        })
    });
    let meta_ok = o.get("provider_metadata").is_none_or(|m| {
        m.as_object()
            .is_some_and(|m| m.values().all(Value::is_object))
    });
    answers_ok
        && usage_ok
        && meta_ok
        && o.get("id").is_none_or(Value::is_string)
        && o.get("provider").is_none_or(Value::is_string)
}

/// `SystemOne.toResponse`: map the answers, keyed by question name, back to the request's question order.
pub fn to_response(
    data: &Object,
    request: &DecisionRequest,
    metadata_key: &str,
    invalid: &dyn Fn(String) -> AIError,
) -> Result<DecisionResponse, AIError> {
    let answers = data
        .get("answers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let names: Vec<&str> = request
        .questions
        .iter()
        .filter_map(|q| q.get("name").and_then(Value::as_str))
        .collect();
    if answers.len() != names.len() || !names.iter().all(|n| answers.contains_key(*n)) {
        return Err(invalid(
            "System One answers do not match the requested questions".into(),
        ));
    }
    let mapped: Vec<Object> = request
        .questions
        .iter()
        .map(|q| {
            let name = q.get("name").and_then(Value::as_str).unwrap_or_default();
            let answer = answers
                .get(name)
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    invalid("System One answers do not match the requested questions".into())
                })?;
            Ok(to_answer(q, answer))
        })
        .collect::<Result<_, AIError>>()?;
    let usage_raw = data.get("usage").and_then(Value::as_object);
    let usage = usage_raw.map(|u| {
        let input = u.get("input_tokens").and_then(Value::as_f64);
        let output = u.get("output_tokens").and_then(Value::as_f64);
        DecisionUsage {
            input_tokens: input,
            output_tokens: output,
            total_tokens: total_tokens(input, output, None),
            cost: u.get("cost").and_then(Value::as_f64),
        }
    });
    let mut inner = Object::new();
    inner.insert("model".into(), data["model"].clone());
    if let Some(u) = usage_raw {
        inner.insert("usage".into(), Value::Object(u.clone()));
    }
    if let Some(id) = data.get("id") {
        inner.insert("responseId".into(), id.clone());
    }
    if let Some(p) = data.get("provider") {
        inner.insert("provider".into(), p.clone());
    }
    if let Some(extra) = data
        .get("provider_metadata")
        .and_then(|m| m.get(metadata_key))
        .and_then(Value::as_object)
    {
        for (k, v) in extra {
            inner.insert(k.clone(), v.clone());
        }
    }
    let mut metadata = Object::new();
    metadata.insert(metadata_key.into(), Value::Object(inner));
    Ok(DecisionResponse {
        answers: mapped,
        usage,
        provider_metadata: Some(metadata),
    })
}

/// JS object key order: integer-like keys ascending first, then the rest in insertion order.
fn js_entries(map: &Object) -> Vec<(&String, &Value)> {
    let is_index = |k: &str| {
        k == "0"
            || (!k.starts_with('0')
                && !k.is_empty()
                && k.len() < 10
                && k.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut indexed: Vec<(&String, &Value)> = map.iter().filter(|(k, _)| is_index(k)).collect();
    indexed.sort_by_key(|(k, _)| k.parse::<u64>().unwrap_or(0));
    indexed.extend(map.iter().filter(|(k, _)| !is_index(k)));
    indexed
}

pub(crate) fn to_answer(question: &Object, answer: &Object) -> Object {
    let name = question.get("name").cloned().unwrap_or(Value::Null);
    let mut out = Object::new();
    out.insert("name".into(), name);
    let empty = Object::new();
    let probabilities = answer
        .get("probabilities")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    match answer.get("type").and_then(Value::as_str) {
        Some("refusal") => {
            out.insert("type".into(), json!("error"));
            out.insert("reason".into(), json!("refusal"));
            if let Some(message) = answer.get("message") {
                out.insert("message".into(), message.clone());
            }
        }
        Some("noul") => {
            out.insert("type".into(), json!("predicate"));
            out.insert("probability".into(), answer["noul"].clone());
        }
        Some("choice") => {
            let choices: Vec<Value> =
                if question.get("type").and_then(Value::as_str) == Some("choice") {
                    question
                        .get("choices")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    vec![]
                };
            let value = |key: &str| -> Value {
                choices
                    .iter()
                    .find(|c| key_of(c.get("value")) == key)
                    .and_then(|c| c.get("value").cloned())
                    .unwrap_or(json!(key))
            };
            let rank = |key: &str| {
                choices
                    .iter()
                    .position(|c| key_of(c.get("value")) == key)
                    .unwrap_or(choices.len())
            };
            let mut entries = js_entries(probabilities);
            entries.sort_by_key(|(k, _)| rank(k));
            out.insert("type".into(), json!("choice"));
            out.insert(
                "choice".into(),
                value(answer["choice"].as_str().unwrap_or_default()),
            );
            out.insert(
                "probabilities".into(),
                Value::Array(
                    entries
                        .into_iter()
                        .map(|(k, p)| json!({ "value": value(k), "probability": p }))
                        .collect(),
                ),
            );
            out.insert("confidence".into(), answer["confidence"].clone());
        }
        _ => {
            let levels: Vec<Value> =
                if question.get("type").and_then(Value::as_str) == Some("score") {
                    question
                        .get("levels")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    vec![]
                };
            let mut items: Vec<(f64, Value)> = js_entries(probabilities)
                .into_iter()
                .map(|(k, p)| {
                    let n: f64 = k.parse().unwrap_or(f64::NAN);
                    let label = (n.fract() == 0.0 && n >= 0.0)
                        .then(|| levels.get(n as usize).and_then(|l| l.get("label")).cloned())
                        .flatten()
                        .unwrap_or(json!(k));
                    (
                        n,
                        json!({ "value": crate::json::num(n), "label": label, "probability": p }),
                    )
                })
                .collect();
            items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            out.insert("type".into(), json!("score"));
            out.insert("score".into(), answer["score"].clone());
            out.insert(
                "probabilities".into(),
                Value::Array(items.into_iter().map(|(_, v)| v).collect()),
            );
            out.insert("confidence".into(), answer["confidence"].clone());
        }
    }
    out
}

/// Decode a System One document (or one wrapped by `unwrap`) and map it to a [`DecisionResponse`].
fn decode_with(
    response: &MediaResponse,
    request: &DecisionRequest,
    metadata_key: &str,
    id: &str,
    name: &str,
    provider: &str,
    unwrap: fn(&Value) -> Option<&Value>,
) -> Result<DecisionResponse, AIError> {
    let ident = identity(id, name, provider);
    let invalid = |message: String| ident.invalid(response, message);
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|_| invalid(format!("{name} returned an invalid response")))?;
    let data = unwrap(&value)
        .filter(|d| valid_response(d))
        .ok_or_else(|| invalid(format!("{name} returned an invalid response")))?;
    let data = data
        .as_object()
        .ok_or_else(|| invalid(format!("{name} returned an invalid response")))?;
    to_response(data, request, metadata_key, &invalid)
}

/// The System One protocol with a body shape: `system-one` (media in assets), Baseten's `baseten-system-one`
/// (`state.messages`) and Cloudflare's `cloudflare-run-decisions` (`{model, input}`, media in root lists).
pub struct SystemOne {
    pub id: &'static str,
    pub fallback: MediaInput,
    pub cloudflare: bool,
}

impl DecisionProtocol for SystemOne {
    fn id(&self) -> &str {
        self.id
    }
    fn name(&self) -> &str {
        if self.cloudflare {
            "Cloudflare Run"
        } else {
            NAME
        }
    }
    fn inline_media(&self) -> bool {
        true
    }

    fn body(&self, request: &DecisionRequest) -> Result<Object, AIError> {
        let body = encode_body(request, self.fallback)?;
        if self.cloudflare {
            let mut out = Object::new();
            out.insert("model".into(), json!(request.model.id));
            out.insert("input".into(), Value::Object(body));
            return Ok(out);
        }
        let mut out = body;
        out.insert("model".into(), json!(request.model.id));
        Ok(out)
    }

    fn decode(
        &self,
        response: &MediaResponse,
        request: &DecisionRequest,
        metadata_key: &str,
    ) -> Result<DecisionResponse, AIError> {
        if self.cloudflare {
            // Workers AI models answer with the System One response; third-party models such as TypeSafe Jev wrap
            // it in a completed run record.
            return decode_with(
                response,
                request,
                metadata_key,
                "cloudflare-run-decisions",
                "Cloudflare Run",
                "cloudflare-workers-ai",
                |v| {
                    let result = v.get("result")?;
                    if result.get("answers").is_some() {
                        return Some(result);
                    }
                    (result.get("state").and_then(Value::as_str) == Some("Completed"))
                        .then(|| result.get("result"))
                        .flatten()
                },
            );
        }
        decode_with(
            response,
            request,
            metadata_key,
            ID,
            NAME,
            "typesafe-ai",
            |v| Some(v),
        )
    }
}

/// `SystemOne.route`: TypeSafe's API, the reference System One host.
pub fn route() -> DecisionRoute {
    DecisionRoute::new(
        ID,
        "typesafe-ai",
        Arc::new(SystemOne {
            id: ID,
            fallback: MediaInput::Assets,
            cloudflare: false,
        }),
        MediaEndpoint::new(Some(DEFAULT_BASE_URL), DEFAULT_PATH),
    )
}

/// Baseten's decision route: media only as parts in a user message inside `state.messages`.
pub fn baseten_route(base_url: &str) -> DecisionRoute {
    DecisionRoute::new(
        "baseten-system-one",
        "baseten",
        Arc::new(SystemOne {
            id: "baseten-system-one",
            fallback: MediaInput::StateMessages,
            cloudflare: false,
        }),
        MediaEndpoint::new(Some(base_url), DEFAULT_PATH),
    )
}

/// `CloudflareRunDecisions.route`: providers set the Run API base with `with_base_url`.
pub fn cloudflare_route() -> DecisionRoute {
    DecisionRoute::new(
        "cloudflare-run-decisions",
        "cloudflare-workers-ai",
        Arc::new(SystemOne {
            id: "cloudflare-run-decisions",
            fallback: MediaInput::Root,
            cloudflare: true,
        }),
        MediaEndpoint::new(None, ""),
    )
}

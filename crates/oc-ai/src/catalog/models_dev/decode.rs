//! Decoders from raw models.dev v2 JSON into the private `Source*` shapes, with path-qualified errors.

use crate::catalog::config::{ConfigReasoning, ConfigReasoningBudget};
use crate::catalog::types::{HeaderMap, headers_from_value};
use crate::json::Object;
use serde_json::Value;

type Decoded<T> = Result<T, String>;

fn expected(path: &str, what: &str, actual: Option<&Value>) -> String {
    match actual {
        None => format!("Missing key\n  at {path}"),
        Some(value) => format!("Expected {what}, got {value}\n  at {path}"),
    }
}

fn d_object<'a>(value: &'a Value, path: &str) -> Decoded<&'a Object> {
    value
        .as_object()
        .ok_or_else(|| expected(path, "object", Some(value)))
}

fn d_string(value: Option<&Value>, path: &str) -> Decoded<String> {
    match value {
        Some(Value::String(s)) => Ok(s.clone()),
        other => Err(expected(path, "string", other)),
    }
}

fn d_opt_string(value: Option<&Value>, path: &str) -> Decoded<Option<String>> {
    value.map(|v| d_string(Some(v), path)).transpose()
}

fn d_number(value: Option<&Value>, path: &str) -> Decoded<f64> {
    match value {
        Some(Value::Number(n)) => n
            .as_f64()
            .ok_or_else(|| expected(path, "a finite number", value)),
        other => Err(expected(path, "a finite number", other)),
    }
}

fn d_opt_number(value: Option<&Value>, path: &str) -> Decoded<Option<f64>> {
    value.map(|v| d_number(Some(v), path)).transpose()
}

fn d_opt_int(value: Option<&Value>, path: &str) -> Decoded<Option<i64>> {
    match d_opt_number(value, path)? {
        Some(n) if n.fract() != 0.0 || n.abs() > 9_007_199_254_740_991.0 => {
            Err(expected(path, "an integer", value))
        }
        other => Ok(other.map(|n| n as i64)),
    }
}

fn d_bool(value: Option<&Value>, path: &str) -> Decoded<bool> {
    match value {
        Some(Value::Bool(b)) => Ok(*b),
        other => Err(expected(path, "boolean", other)),
    }
}

fn d_opt_bool(value: Option<&Value>, path: &str) -> Decoded<Option<bool>> {
    value.map(|v| d_bool(Some(v), path)).transpose()
}

fn d_strings(value: Option<&Value>, path: &str) -> Decoded<Vec<String>> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, v)| d_string(Some(v), &format!("{path}[{i}]")))
            .collect(),
        other => Err(expected(path, "array", other)),
    }
}

fn d_record<'a>(value: Option<&'a Value>, path: &str) -> Decoded<&'a Object> {
    match value {
        Some(Value::Object(o)) => Ok(o),
        other => Err(expected(path, "object", other)),
    }
}

fn d_opt_record<'a>(value: Option<&'a Value>, path: &str) -> Decoded<Option<&'a Object>> {
    value.map(|v| d_record(Some(v), path)).transpose()
}

/// A cache write price: one price, or prices keyed by TTL (opencode keeps the first).
#[derive(Debug, Clone)]
enum CacheWrite {
    Price(f64),
    Ttl(Option<f64>),
}

impl CacheWrite {
    fn first(&self) -> Option<f64> {
        match self {
            CacheWrite::Price(p) => Some(*p),
            CacheWrite::Ttl(first) => *first,
        }
    }
}

fn d_cache_write(value: Option<&Value>, path: &str) -> Decoded<Option<CacheWrite>> {
    match value {
        None => Ok(None),
        Some(Value::Number(_)) => Ok(Some(CacheWrite::Price(d_number(value, path)?))),
        Some(Value::Object(o)) => {
            let mut first = None;
            for (i, (k, v)) in o.iter().enumerate() {
                let price = d_number(Some(v), &format!("{path}[\"{k}\"]"))?;
                if i == 0 {
                    first = Some(price);
                }
            }
            Ok(Some(CacheWrite::Ttl(first)))
        }
        other => Err(expected(path, "number | record", other)),
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct CachePrices {
    pub(super) read: Option<f64>,
    write: Option<CacheWrite>,
    explicit_write: Option<CacheWrite>,
}

fn d_cache_prices(value: Option<&Value>, path: &str) -> Decoded<Option<CachePrices>> {
    let Some(o) = d_opt_record(value, path)? else {
        return Ok(None);
    };
    let explicit_write = match d_opt_record(o.get("explicit"), &format!("{path}[\"explicit\"]"))? {
        Some(e) => d_cache_write(e.get("write"), &format!("{path}[\"explicit\"][\"write\"]"))?,
        None => None,
    };
    Ok(Some(CachePrices {
        read: d_opt_number(o.get("read"), &format!("{path}[\"read\"]"))?,
        write: d_cache_write(o.get("write"), &format!("{path}[\"write\"]"))?,
        explicit_write,
    }))
}

/// `cacheWrite(cache)`: the first TTL listed, else the explicit cache's.
pub(super) fn cache_write(cache: Option<&CachePrices>) -> Option<f64> {
    let cache = cache?;
    cache
        .write
        .as_ref()
        .and_then(CacheWrite::first)
        .or_else(|| cache.explicit_write.as_ref().and_then(CacheWrite::first))
}

/// A number scales every price below it; an object scales only the prices it names.
#[derive(Debug, Clone)]
pub(super) enum Factor {
    Num(f64),
    Map(Vec<(String, Factor)>),
}

fn d_factor(value: Option<&Value>, path: &str) -> Decoded<Factor> {
    match value {
        Some(Value::Number(_)) => Ok(Factor::Num(d_number(value, path)?)),
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| Ok((k.clone(), d_factor(Some(v), &format!("{path}[\"{k}\"]"))?)))
            .collect::<Decoded<Vec<_>>>()
            .map(Factor::Map),
        other => Err(expected(path, "number | record", other)),
    }
}

#[derive(Debug, Clone)]
pub(super) struct InputOverride {
    pub(super) when: Object,
    pub(super) price: Option<f64>,
    pub(super) cache: Option<CachePrices>,
}

#[derive(Debug, Clone)]
pub(super) struct SourceInput {
    pub(super) unit: Option<String>,
    pub(super) price: f64,
    pub(super) cache: Option<CachePrices>,
    pub(super) overrides: Vec<InputOverride>,
}

#[derive(Debug, Clone)]
pub(super) struct OutputOverride {
    pub(super) when: Object,
    pub(super) price: Option<f64>,
}

#[derive(Debug, Clone)]
pub(super) struct SourceOutput {
    pub(super) unit: Option<String>,
    pub(super) price: f64,
    pub(super) overrides: Vec<OutputOverride>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SourceCost {
    pub(super) input: Option<SourceInput>,
    pub(super) output: Option<SourceOutput>,
    pub(super) multipliers: Vec<(Object, Factor)>,
}

fn d_array<'a>(value: Option<&'a Value>, path: &str) -> Decoded<Option<&'a Vec<Value>>> {
    match value {
        None => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items)),
        other => Err(expected(path, "array", other)),
    }
}

fn d_cost(value: Option<&Value>, path: &str) -> Decoded<Option<SourceCost>> {
    let Some(o) = d_opt_record(value, path)? else {
        return Ok(None);
    };
    let mut out = SourceCost::default();
    let text_path = format!("{path}[\"text\"]");
    if let Some(text) = d_opt_record(o.get("text"), &text_path)? {
        let input_path = format!("{text_path}[\"input\"]");
        if let Some(input) = d_opt_record(text.get("input"), &input_path)? {
            let mut overrides = vec![];
            for (i, item) in d_array(
                input.get("overrides"),
                &format!("{input_path}[\"overrides\"]"),
            )?
            .into_iter()
            .flatten()
            .enumerate()
            {
                let p = format!("{input_path}[\"overrides\"][{i}]");
                let item = d_object(item, &p)?;
                overrides.push(InputOverride {
                    when: d_record(item.get("when"), &format!("{p}[\"when\"]"))?.clone(),
                    price: d_opt_number(item.get("price"), &format!("{p}[\"price\"]"))?,
                    cache: d_cache_prices(item.get("cache"), &format!("{p}[\"cache\"]"))?,
                });
            }
            out.input = Some(SourceInput {
                unit: d_opt_string(input.get("unit"), &format!("{input_path}[\"unit\"]"))?,
                price: d_number(input.get("price"), &format!("{input_path}[\"price\"]"))?,
                cache: d_cache_prices(input.get("cache"), &format!("{input_path}[\"cache\"]"))?,
                overrides,
            });
        }
        let output_path = format!("{text_path}[\"output\"]");
        if let Some(output) = d_opt_record(text.get("output"), &output_path)? {
            let mut overrides = vec![];
            for (i, item) in d_array(
                output.get("overrides"),
                &format!("{output_path}[\"overrides\"]"),
            )?
            .into_iter()
            .flatten()
            .enumerate()
            {
                let p = format!("{output_path}[\"overrides\"][{i}]");
                let item = d_object(item, &p)?;
                overrides.push(OutputOverride {
                    when: d_record(item.get("when"), &format!("{p}[\"when\"]"))?.clone(),
                    price: d_opt_number(item.get("price"), &format!("{p}[\"price\"]"))?,
                });
            }
            out.output = Some(SourceOutput {
                unit: d_opt_string(output.get("unit"), &format!("{output_path}[\"unit\"]"))?,
                price: d_number(output.get("price"), &format!("{output_path}[\"price\"]"))?,
                overrides,
            });
        }
    }
    for (i, item) in d_array(o.get("multipliers"), &format!("{path}[\"multipliers\"]"))?
        .into_iter()
        .flatten()
        .enumerate()
    {
        let p = format!("{path}[\"multipliers\"][{i}]");
        let item = d_object(item, &p)?;
        out.multipliers.push((
            d_record(item.get("when"), &format!("{p}[\"when\"]"))?.clone(),
            d_factor(item.get("factor"), &format!("{p}[\"factor\"]"))?,
        ));
    }
    Ok(Some(out))
}

/// `ConfigProvider.Reasoning`: `{supported: false}` or `{supported: true, toggle?, effort?, budget?}`.
fn d_reasoning(value: Option<&Value>, path: &str) -> Decoded<ConfigReasoning> {
    let o = d_record(value, path)?;
    match o.get("supported") {
        Some(Value::Bool(false)) => Ok(ConfigReasoning::default()),
        Some(Value::Bool(true)) => {
            let budget = match d_opt_record(o.get("budget"), &format!("{path}[\"budget\"]"))? {
                Some(b) => Some(ConfigReasoningBudget {
                    min: d_opt_int(b.get("min"), &format!("{path}[\"budget\"][\"min\"]"))?,
                    max: d_opt_int(b.get("max"), &format!("{path}[\"budget\"][\"max\"]"))?,
                }),
                None => None,
            };
            Ok(ConfigReasoning {
                supported: true,
                toggle: d_opt_bool(o.get("toggle"), &format!("{path}[\"toggle\"]"))?,
                effort: o
                    .get("effort")
                    .map(|v| d_strings(Some(v), &format!("{path}[\"effort\"]")))
                    .transpose()?,
                budget,
            })
        }
        other => Err(expected(
            &format!("{path}[\"supported\"]"),
            "boolean",
            other,
        )),
    }
}

#[derive(Debug, Clone)]
pub(super) struct SourceLimit {
    pub(super) context: Option<f64>,
    pub(super) input: Option<f64>,
    pub(super) output: Option<f64>,
}

#[derive(Debug, Clone)]
pub(super) struct SourceModel {
    pub(super) id: String,
    pub(super) kind: String,
    pub(super) name: String,
    pub(super) family: Option<String>,
    pub(super) release_date: String,
    pub(super) status: Option<String>,
    pub(super) input: Vec<String>,
    pub(super) output: Vec<String>,
    pub(super) tools: bool,
    pub(super) reasoning: ConfigReasoning,
    pub(super) reasoning_default: Option<Value>,
    pub(super) temperature: Option<bool>,
    pub(super) top_p: Option<bool>,
    pub(super) top_k: Option<bool>,
    /// `capabilities.service_tier` (decoded for its shape; the speeds that read it are opt-in).
    // reason: decoded for its shape only; nothing reads the value yet.
    #[allow(dead_code)]
    pub(super) service_tier: Option<Vec<String>>,
    pub(super) recommended_api: Option<String>,
    pub(super) limit: Option<SourceLimit>,
    pub(super) cost: Option<SourceCost>,
    /// Ordered: the first API is the model's default.
    pub(super) api: Object,
    pub(super) modes: Option<Object>,
}

pub(super) fn d_model(value: &Value) -> Decoded<SourceModel> {
    let o = d_object(value, "")?;
    let field = |key: &str| format!("[\"{key}\"]");
    let modalities = d_record(o.get("modalities"), &field("modalities"))?;
    let capabilities = d_record(o.get("capabilities"), &field("capabilities"))?;
    let tools = d_record(capabilities.get("tools"), "[\"capabilities\"][\"tools\"]")?;
    let limit = match d_opt_record(o.get("limit"), &field("limit"))? {
        Some(l) => Some(SourceLimit {
            context: d_opt_number(l.get("context"), "[\"limit\"][\"context\"]")?,
            input: d_opt_number(l.get("input"), "[\"limit\"][\"input\"]")?,
            output: d_opt_number(l.get("output"), "[\"limit\"][\"output\"]")?,
        }),
        None => None,
    };
    let modes = match d_opt_record(o.get("experimental"), &field("experimental"))? {
        Some(e) => d_opt_record(e.get("modes"), "[\"experimental\"][\"modes\"]")?.cloned(),
        None => None,
    };
    Ok(SourceModel {
        id: d_string(o.get("id"), &field("id"))?,
        kind: d_string(o.get("type"), &field("type"))?,
        name: d_string(o.get("name"), &field("name"))?,
        family: d_opt_string(o.get("family"), &field("family"))?,
        release_date: d_string(o.get("release_date"), &field("release_date"))?,
        status: d_opt_string(o.get("status"), &field("status"))?,
        input: d_strings(modalities.get("input"), "[\"modalities\"][\"input\"]")?,
        output: d_strings(modalities.get("output"), "[\"modalities\"][\"output\"]")?,
        tools: d_bool(
            tools.get("supported"),
            "[\"capabilities\"][\"tools\"][\"supported\"]",
        )?,
        reasoning: d_reasoning(
            capabilities.get("reasoning"),
            "[\"capabilities\"][\"reasoning\"]",
        )?,
        reasoning_default: capabilities
            .get("reasoning")
            .and_then(Value::as_object)
            .and_then(|r| r.get("default"))
            .cloned(),
        temperature: d_opt_bool(
            capabilities.get("temperature"),
            "[\"capabilities\"][\"temperature\"]",
        )?,
        top_p: d_opt_bool(capabilities.get("topP"), "[\"capabilities\"][\"topP\"]")?,
        top_k: d_opt_bool(capabilities.get("topK"), "[\"capabilities\"][\"topK\"]")?,
        // The faster and slower ways the provider serves the model, such as "priority" or "flex".
        service_tier: match capabilities.get("service_tier") {
            None => None,
            value => Some(d_strings(value, "[\"capabilities\"][\"service_tier\"]")?),
        },
        recommended_api: o
            .get("recommended_api")
            .and_then(Value::as_str)
            .map(str::to_string),
        limit,
        cost: d_cost(o.get("cost"), &field("cost"))?,
        api: d_record(o.get("api"), &field("api"))?.clone(),
        modes,
    })
}

/// One `api` entry (`SourceApi`); entries this version doesn't understand are skipped.
#[derive(Debug, Clone, Default)]
pub(super) struct SourceApi {
    pub(super) base_url: Option<String>,
    /// `capabilities.tools.freeform`: format names; those this version doesn't know are skipped when the route is built.
    pub(super) freeform: Option<Vec<String>>,
    pub(super) aisdk: Option<String>,
    pub(super) opencodeai: Option<String>,
    pub(super) reasoning_field: Option<String>,
    pub(super) max_tokens_field: Option<String>,
    pub(super) media_input: Option<String>,
    /// `capabilities.effort_updates` / `system_updates`: mid-conversation parameter
    /// updates the API accepts (only a tested `true` turns the flag on upstream).
    pub(super) effort_updates: Option<bool>,
    pub(super) system_updates: Option<bool>,
}

pub(super) fn d_api(value: &Value) -> Option<SourceApi> {
    let decode = || -> Decoded<SourceApi> {
        let o = d_object(value, "")?;
        let mut out = SourceApi {
            base_url: d_opt_string(o.get("base_url"), "")?,
            ..Default::default()
        };
        if let Some(capabilities) = d_opt_record(o.get("capabilities"), "")? {
            out.effort_updates = d_opt_bool(capabilities.get("effort_updates"), "")?;
            out.system_updates = d_opt_bool(capabilities.get("system_updates"), "")?;
            if let Some(tools) = d_opt_record(capabilities.get("tools"), "")? {
                out.freeform = tools
                    .get("freeform")
                    .map(|f| d_strings(Some(f), ""))
                    .transpose()?;
            }
        }
        if let Some(sdk) = d_opt_record(o.get("sdk"), "")? {
            out.aisdk = d_opt_string(sdk.get("aisdk"), "")?;
            out.opencodeai = d_opt_string(sdk.get("opencodeai"), "")?;
        }
        if let Some(c) = d_opt_record(o.get("compatibility"), "")? {
            out.reasoning_field = d_opt_string(c.get("reasoning_field"), "")?;
            out.max_tokens_field = d_opt_string(c.get("max_tokens_field"), "")?;
            out.media_input = d_opt_string(c.get("media_input"), "")?;
        }
        Ok(out)
    };
    decode().ok()
}

/// One experimental mode (`SourceMode`).
#[derive(Debug, Clone, Default)]
pub(super) struct SourceMode {
    pub(super) service_tier: Option<String>,
    pub(super) cost: Option<SourceCost>,
    pub(super) body: Option<Object>,
    pub(super) headers: Option<HeaderMap>,
}

pub(super) fn d_mode(value: &Value) -> Option<SourceMode> {
    let decode = || -> Decoded<SourceMode> {
        let o = d_object(value, "")?;
        let headers = match d_opt_record(o.get("headers"), "")? {
            Some(h) => Some(
                headers_from_value(&Value::Object(h.clone()))
                    .ok_or_else(|| "headers".to_string())?,
            ),
            None => None,
        };
        Ok(SourceMode {
            service_tier: d_opt_string(o.get("service_tier"), "")?,
            cost: d_cost(o.get("cost"), "")?,
            body: d_opt_record(o.get("body"), "")?.cloned(),
            headers,
        })
    };
    decode().ok()
}

pub(super) struct SourceProvider<'a> {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) env: Vec<String>,
    pub(super) models: &'a Object,
}

pub(super) fn d_provider(value: &Value) -> Option<SourceProvider<'_>> {
    let o = value.as_object()?;
    Some(SourceProvider {
        id: d_string(o.get("id"), "").ok()?,
        name: d_string(o.get("name"), "").ok()?,
        env: d_strings(o.get("env"), "").ok()?,
        models: d_record(o.get("models"), "").ok()?,
    })
}

// ---------------------------------------------------------------------------------------------
// Normalization
// ---------------------------------------------------------------------------------------------

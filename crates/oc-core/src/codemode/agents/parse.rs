//! Argument parsing and JSON<->host-value conversion for `agent()`/`llm()`
//! (split from `agents` for size).

use oc_codemode::host::HostValue;
use serde_json::Value;

pub(super) struct StartParsed {
    pub(super) agent: Option<String>,
    pub(super) model: Option<String>,
    pub(super) label: Option<String>,
}

pub(super) fn parse_start(args: &[HostValue]) -> Result<StartParsed, String> {
    if args.len() > 1 {
        return Err("agent.start() accepts at most one options object.".into());
    }
    let mut out = StartParsed {
        agent: None,
        model: None,
        label: None,
    };
    if let Some(value) = args.first() {
        let HostValue::Object(fields) = value else {
            return Err("agent.start() options must be an object.".into());
        };
        for (key, value) in fields {
            match (key.as_str(), value) {
                ("agent", HostValue::String(value)) => out.agent = Some(value.clone()),
                ("model", HostValue::String(value)) => out.model = Some(value.clone()),
                ("label", HostValue::String(value)) => out.label = Some(value.clone()),
                _ => {
                    return Err(
                        "agent.start() options are invalid (valid options: agent, model, label)"
                            .into(),
                    );
                }
            }
        }
    }
    Ok(out)
}

pub(super) struct WorkerAskParsed {
    pub(super) message: String,
    pub(super) schema: Option<Value>,
    pub(super) retries: usize,
}

pub(super) fn parse_worker_ask(args: &[HostValue]) -> Result<WorkerAskParsed, String> {
    if args.len() > 2 {
        return Err("ask(message, options?) accepts at most two arguments.".into());
    }
    let message = match args.first() {
        Some(HostValue::String(message)) if !message.trim().is_empty() => message.clone(),
        _ => return Err("ask(message, options?) needs a non-empty message string.".into()),
    };
    let mut parsed = WorkerAskParsed {
        message,
        schema: None,
        retries: 0,
    };
    if let Some(options) = args.get(1) {
        let HostValue::Object(fields) = options else {
            return Err("ask() options must be an object.".into());
        };
        for (key, value) in fields {
            match (key.as_str(), value) {
                ("schema", HostValue::Object(_)) => parsed.schema = Some(to_json(value.clone())),
                ("retries", HostValue::Number(value))
                    if *value >= 0.0 && *value <= 3.0 && value.fract() == 0.0 =>
                {
                    parsed.retries = *value as usize
                }
                ("retries", _) => return Err("retries must be an integer from 0 through 3.".into()),
                _ => {
                    return Err("ask() options are invalid (valid options: schema, retries)".into());
                }
            }
        }
    }
    Ok(parsed)
}

pub(super) struct Parsed {
    pub(super) prompt: String,
    pub(super) agent: Option<String>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) system: Option<String>,
    pub(super) label: Option<String>,
    pub(super) schema: Option<Value>,
    pub(super) retries: usize,
}

pub(super) fn parse(kind: &str, args: &[HostValue]) -> Result<Parsed, String> {
    if args.len() > 2 {
        return Err(format!("{kind}() accepts at most two arguments."));
    }
    let prompt = match args.first() {
        Some(HostValue::String(value)) if !value.trim().is_empty() => value.clone(),
        _ => {
            return Err(format!(
                "{kind}(prompt, options?) needs a non-empty prompt string."
            ));
        }
    };
    let mut out = Parsed {
        prompt,
        agent: None,
        model: None,
        effort: None,
        system: None,
        label: None,
        schema: None,
        retries: 0,
    };
    if let Some(value) = args.get(1) {
        let HostValue::Object(fields) = value else {
            return Err(format!("{kind}() options must be an object."));
        };
        for (key, value) in fields {
            match (key.as_str(), value) {
                ("agent", HostValue::String(v)) if kind == "agent" => out.agent = Some(v.clone()),
                ("model", HostValue::String(v)) => out.model = Some(v.clone()),
                ("effort", HostValue::String(v))
                    if ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
                        .contains(&v.as_str()) =>
                {
                    out.effort = Some(v.clone())
                }
                ("system", HostValue::String(v)) if kind == "llm" => out.system = Some(v.clone()),
                ("label", HostValue::String(v)) => out.label = Some(v.clone()),
                ("schema", HostValue::Object(_)) => out.schema = Some(to_json(value.clone())),
                ("retries", HostValue::Number(v)) if *v >= 0.0 && *v <= 3.0 && v.fract() == 0.0 => {
                    out.retries = *v as usize
                }
                ("retries", _) => return Err("retries must be an integer from 0 through 3.".into()),
                _ => {
                    return Err(format!(
                        "{kind}() options are invalid (valid options: {})",
                        if kind == "agent" {
                            "agent, model, effort, label, schema, retries"
                        } else {
                            "model, effort, system, label, schema, retries"
                        }
                    ));
                }
            }
        }
    }
    Ok(out)
}

pub(super) fn to_json(value: HostValue) -> Value {
    match value {
        HostValue::Null | HostValue::Undefined => Value::Null,
        HostValue::Bool(v) => Value::Bool(v),
        HostValue::Number(v) => serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        HostValue::String(v) => Value::String(v),
        HostValue::Array(values) => Value::Array(values.into_iter().map(to_json).collect()),
        HostValue::Object(values) => {
            Value::Object(values.into_iter().map(|(k, v)| (k, to_json(v))).collect())
        }
        _ => Value::Null,
    }
}

pub(super) fn to_host(value: Value) -> HostValue {
    match value {
        Value::Null => HostValue::Null,
        Value::Bool(v) => HostValue::Bool(v),
        Value::Number(v) => HostValue::Number(v.as_f64().unwrap_or(f64::NAN)),
        Value::String(v) => HostValue::String(v),
        Value::Array(values) => HostValue::Array(values.into_iter().map(to_host).collect()),
        Value::Object(values) => {
            HostValue::Object(values.into_iter().map(|(k, v)| (k, to_host(v))).collect())
        }
    }
}

//! Tool calls from programs: admission, hooks, the call future, `search` from programs, and host value conversion.

use std::sync::Arc;

use futures::future::LocalBoxFuture;
use serde_json::{Map, Value as Json, json};

use super::ToolTarget;
use super::prepared::canonical_segments;
use crate::ast::Loc;
use crate::data::{from_json, quote};
use crate::host::{CallResult, Host, HostValue, ToolCallError, ToolInvocation};
use crate::interp::errors::{DiagnosticKind, JsResult, Thrown, locate, tool_runtime_error};
use crate::interp::extensions::Crossed;
use crate::interp::runner::Resolving;
use crate::interp::{Rt, Site};
use crate::value::Value;

fn schema_error(message: &str, path: Option<&str>) -> String {
    match path {
        Some(p) => format!("SchemaError({message}\n  at [{}])", quote(p)),
        None => format!("SchemaError({message})"),
    }
}

/// Decodes `search` input like its Effect Schema.
pub(super) fn decode_search_input(input: Option<&Json>) -> Result<Map<String, Json>, String> {
    let Some(Json::Object(map)) = input else {
        return Err(schema_error("Expected object", None));
    };
    for key in ["query", "namespace"] {
        if let Some(v) = map.get(key)
            && !v.is_string()
        {
            return Err(schema_error("Expected string", Some(key)));
        }
    }
    for (key, minimum, exclusive) in [("limit", 0.0, true), ("offset", 0.0, false)] {
        let Some(v) = map.get(key) else { continue };
        let Some(n) = v.as_f64() else {
            return Err(schema_error("Expected number", Some(key)));
        };
        if n.fract() != 0.0 || n.abs() > 9007199254740991.0 {
            return Err(schema_error("Expected an integer", Some(key)));
        }
        if exclusive && n <= minimum {
            return Err(schema_error("Expected a value greater than 0", Some(key)));
        }
        if !exclusive && n < minimum {
            return Err(schema_error(
                "Expected a value greater than or equal to 0",
                Some(key),
            ));
        }
    }
    Ok(map.clone())
}

/// Reports an interrupted call to `tool_after` when the call's future is dropped before it settles.
struct AfterGuard {
    host: Arc<dyn Host>,
    call: Option<ToolInvocation>,
}

impl Drop for AfterGuard {
    fn drop(&mut self) {
        if let Some(call) = self.call.take() {
            self.host.tool_after(&call, &CallResult::Interrupted);
        }
    }
}

/// One host tool call (`ToolRuntime.execute`/`search`): resolution, input decoding, admission, hooks, the call, and
/// output handling. Its synchronous part (everything up to the first host suspension) runs when it is first polled.
fn tool_work(
    rt: &Rt,
    target: ToolTarget,
    args: Vec<HostValue>,
) -> LocalBoxFuture<'static, Result<Option<Json>, Thrown>> {
    let rt = rt.clone();
    Box::pin(async move {
        let tools = &rt.tools;
        let (name, def) = match target {
            ToolTarget::Search => ("search".to_string(), None),
            ToolTarget::Path(path) => {
                let rc: Vec<std::rc::Rc<str>> =
                    path.iter().map(|s| std::rc::Rc::from(s.as_str())).collect();
                let segments = canonical_segments(&rc);
                // Models often write `tools.search(...)` for the bare `search(...)`; honor it unless a tool owns it.
                if segments.len() == 1
                    && segments[0] == "search"
                    && tools.prepared.lookup(&segments).is_none()
                {
                    ("search".to_string(), None)
                } else {
                    let def = tools.prepared.resolve(&segments)?;
                    (segments.join("."), Some(def))
                }
            }
        };
        // `search("notes")` is shorthand for `search({ query: "notes" })` (2.3.1, #64347).
        let mut args = args;
        if def.is_none()
            && let Some(HostValue::String(query)) = args.first()
        {
            args[0] = HostValue::Object(vec![("query".into(), HostValue::String(query.clone()))]);
        }
        // Arguments arrive as host copies and become JSON here (2.3.1, `tool-runtime.ts` `toJson`).
        let json_args = args
            .iter()
            .map(host_to_json)
            .collect::<Result<Vec<_>, Thrown>>()?;
        let normalized: Vec<Option<Json>> = if json_args.is_empty() {
            vec![Some(json!({}))]
        } else {
            json_args
        };
        if normalized.len() != 1 {
            return Err(tool_runtime_error(
                DiagnosticKind::InvalidToolInput,
                format!("Tool '{name}' expects at most one input object."),
                Vec::new(),
            ));
        }
        let raw_input = normalized
            .into_iter()
            .next()
            .expect("normalized has exactly one element");
        // A freeform tool takes its one string field directly.
        let raw_input = match (&raw_input, def.as_ref().and_then(|d| d.string_parameter())) {
            (Some(Json::String(text)), Some(parameter)) => Some(json!({ (parameter.name): text })),
            _ => raw_input,
        };
        let invalid = |message: String| {
            tool_runtime_error(
                DiagnosticKind::InvalidToolInput,
                format!("Invalid input for tool '{name}': {message}"),
                if def.is_none() {
                    vec![SEARCH_SUGGESTION.into()]
                } else {
                    vec![
                        "The signature may have changed. Use search to get the current signature."
                            .into(),
                    ]
                },
            )
        };
        let (input, search_request) = match &def {
            None => {
                let request = decode_search_input(raw_input.as_ref()).map_err(invalid)?;
                (Some(Json::Object(request.clone())), Some(request))
            }
            Some(_) => (
                tools.host.decode_input(&name, raw_input).map_err(invalid)?,
                None,
            ),
        };
        tools.record_call(&name)?;
        let invocation = ToolInvocation {
            id: tools.next_call_id(),
            name: name.clone(),
            input: input.clone(),
        };
        let host = tools.host.clone();
        host.tool_before(&invocation).await.map_err(tool_error)?;
        let mut guard = AfterGuard {
            host: host.clone(),
            call: Some(invocation.clone()),
        };
        let outcome: Result<Option<Json>, Thrown> = match search_request {
            Some(request) => Ok(Some(tools.prepared.search(&request))),
            None => match host.call(&name, input).await {
                Ok(value) => Ok(
                    if def
                        .as_ref()
                        .expect("def is Some on the non-search path")
                        .output
                        .is_none()
                    {
                        None
                    } else {
                        value
                    },
                ),
                Err(ToolCallError::Failure(m)) => Err(Thrown::ToolFailure(m.into())),
                Err(ToolCallError::InvalidOutput(m)) => Err(tool_runtime_error(
                    DiagnosticKind::InvalidToolOutput,
                    format!("Invalid output from tool '{name}': {m}"),
                    Vec::new(),
                )),
            },
        };
        let call = guard
            .call
            .take()
            .expect("call was set when the guard was built");
        let result = match &outcome {
            Ok(v) => CallResult::Success(v.clone()),
            Err(Thrown::ToolFailure(m)) => CallResult::Failure(m.to_string()),
            Err(Thrown::ToolFailureAt { message, .. }) => CallResult::Failure(message.to_string()),
            Err(Thrown::ToolRuntime(e)) => CallResult::Failure(e.message.clone()),
            Err(_) => CallResult::Failure(String::new()),
        };
        host.tool_after(&call, &result);
        outcome
    })
}

/// Starts a tool call as host work that runs concurrently with the program; `made` settles in a later job, after
/// the jobs already queued, like I/O. A defect is located at `site`, the call that started the work.
pub fn start_tool(
    rt: &Rt,
    target: ToolTarget,
    args: Vec<HostValue>,
    made: Resolving,
    site: Option<Loc>,
) {
    let work = tool_work(rt, target, args);
    rt.runner.host(Box::pin(async move {
        let outcome = work.await;
        Box::new(move || {
            let rt = crate::interp::rt();
            match outcome {
                Ok(value) => {
                    let value = from_json(&rt, value.as_ref());
                    made.resolve(&rt, value)
                }
                Err(error) => made.reject(&rt, locate(error, site)),
            }
        }) as Box<dyn FnOnce()>
    }));
}

/// The built-in `search`: arguments cross as host copies (promises in them awaited where the call is, as `await`
/// would), then the call runs to completion before any other job, and the result comes back as values that can also
/// be awaited or chained like a Promise.
pub async fn run_search(rt: &Rt, args: Vec<Value>, site: Site) -> JsResult<Value> {
    let _ = site;
    let host_args = loop {
        match crate::interp::extensions::cross_arguments(&args, "search", false)? {
            Crossed::Ready(host_args) => break host_args,
            Crossed::Waiting(waiting) => {
                for p in waiting {
                    crate::interp::runner::await_value(rt, Value::Object(p), None).await?;
                }
            }
        }
    };
    let value = rt
        .runner
        .block_on(rt, tool_work(rt, ToolTarget::Search, host_args))??;
    Ok(crate::interp::promises::promise_like(
        rt,
        from_json(rt, value.as_ref()),
    ))
}

/// What a search input error suggests (2.3.1, #64347).
pub const SEARCH_SUGGESTION: &str = "Pass search a query string or an object, such as search(\"issues\") or search({ namespace: \"github\" }).";

/// A tool argument as JSON, as `JSON.stringify` would give it, with a few departures so a mistake is not a silent
/// `{}` (2.3.1, `tool-runtime.ts` `toJson`): an Error gives its name, message and own fields, a Set its items, a
/// URLSearchParams its query string, and a Uint8Array asks to be encoded as text first. A `__proto__` key is dropped.
pub fn host_to_json(value: &HostValue) -> Result<Option<Json>, Thrown> {
    Ok(Some(match value {
        HostValue::Undefined | HostValue::Function(_) | HostValue::Unrepresentable(_) => {
            return Ok(None);
        }
        HostValue::Null => Json::Null,
        HostValue::Bool(b) => Json::Bool(*b),
        HostValue::String(s) => Json::String(s.clone()),
        HostValue::Number(n) => crate::data::json_number(*n),
        HostValue::Date(t) => {
            if t.is_finite() {
                Json::String(crate::stdlib::date::iso_string(*t))
            } else {
                Json::Null
            }
        }
        HostValue::Url(href) => Json::String(href.clone()),
        HostValue::SearchParams(pairs) => Json::String(
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(pairs.iter())
                .finish(),
        ),
        HostValue::Headers(list) => {
            // `Object.fromEntries(headers)`: a repeated name (only `set-cookie`) keeps its last value.
            let mut out: Vec<(String, Json)> = Vec::new();
            for (k, v) in list {
                match out.iter_mut().find(|(name, _)| name == k) {
                    Some(existing) => existing.1 = Json::String(v.clone()),
                    None => out.push((k.clone(), Json::String(v.clone()))),
                }
            }
            Json::Object(crate::data::js_ordered(out))
        }
        HostValue::Bytes(_) | HostValue::Buffer(_) => {
            return Err(tool_runtime_error(
                DiagnosticKind::InvalidDataValue,
                "A Uint8Array cannot cross to a tool; pass text instead, e.g. `new TextDecoder().decode(bytes)` or `bytes.toBase64()`.".to_string(),
                Vec::new(),
            ));
        }
        HostValue::Array(items) | HostValue::Set(items) => Json::Array(
            items
                .iter()
                .map(|item| Ok(host_to_json(item)?.unwrap_or(Json::Null)))
                .collect::<Result<_, Thrown>>()?,
        ),
        HostValue::SparseArray { length, entries } => {
            if *length > 10_000_000 {
                return Err(tool_runtime_error(
                    DiagnosticKind::InvalidDataValue,
                    format!("An array of {length} items exceeds the 10000000 crossing limit."),
                    Vec::new(),
                ));
            }
            let mut out = vec![Json::Null; *length];
            for (i, v) in entries {
                if *i < *length {
                    out[*i] = host_to_json(v)?.unwrap_or(Json::Null);
                }
            }
            Json::Array(out)
        }
        HostValue::Map(_) | HostValue::RegExp { .. } => Json::Object(Map::new()),
        HostValue::Error {
            name,
            message,
            fields,
            ..
        } => {
            let mut out = vec![
                ("name".to_string(), Json::String(name.clone())),
                ("message".to_string(), Json::String(message.clone())),
            ];
            object_fields(fields, &mut out)?;
            Json::Object(crate::data::js_ordered(out))
        }
        HostValue::Object(fields) => {
            let mut out = Vec::new();
            object_fields(fields, &mut out)?;
            Json::Object(crate::data::js_ordered(out))
        }
        HostValue::GetterThrows(_) => {
            // A live host getter failure has no JSON representation. In tool
            // arguments, refuse it rather than treating it as a successful
            // plain object or silently discarding the exception.
            return Err(tool_runtime_error(
                DiagnosticKind::InvalidDataValue,
                "A host getter threw while copying a tool argument.".to_string(),
                Vec::new(),
            ));
        }
        HostValue::Live(_) => Json::Object(Map::new()),
    }))
}

fn object_fields(
    fields: &[(String, HostValue)],
    out: &mut Vec<(String, Json)>,
) -> Result<(), Thrown> {
    for (key, item) in fields {
        if key == "__proto__" {
            continue;
        }
        if let Some(json) = host_to_json(item)? {
            match out.iter_mut().find(|(k, _)| k == key) {
                Some(existing) => existing.1 = json,
                None => out.push((key.clone(), json)),
            }
        }
    }
    Ok(())
}

fn tool_error(e: ToolCallError) -> Thrown {
    match e {
        ToolCallError::Failure(m) | ToolCallError::InvalidOutput(m) => {
            Thrown::ToolFailure(m.into())
        }
    }
}

//! Opt-in `agent()` and `llm()` Code Mode globals.
//!
//! Calls are scoped to one execution: quotas and concurrency permits cannot leak to later scripts.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use oc_codemode::host::{Extension, HostCall, HostValue, SimpleExtension, host_fn_async};
use oc_tools::{
    Tool, ToolContext, ToolDefinition, ToolResult,
    host::CodeModeAgentRequest,
    tool::{DefinitionContext, ToolError, ToolOptions},
};
use serde_json::Value;
use tokio::sync::Semaphore;

const AGENT_TOTAL: usize = 100;
const LLM_TOTAL: usize = 500;
const AGENT_CONCURRENCY: usize = 16;
const LLM_CONCURRENCY: usize = 32;
const INSTRUCTIONS_KEY: &str = "core/codemode-agents";
pub const METADATA_KEY: &str = "codemodeAgent";
pub const OUTPUT_TOOL: &str = "structured_output";

const GUIDE: &str = "## agent() and llm() in Code Mode\n\n- `await agent(prompt, { agent?, model?, effort?, label?, schema?, retries? })` starts a subagent and returns its final text, or JSON checked against `schema`.\n- `await llm(prompt, { model?, effort?, system?, schema?, retries? })` makes a single model call without conversation history or tools.\n\nPer script, at most 16 agent calls and 32 llm calls may run concurrently; total caps are 100 agents and 500 model calls. Retries are limited to 0 through 3.\n";

pub fn instruction_source(enabled: bool) -> crate::instructions::Source {
    use crate::instructions::{Read, Source};
    Source::new(
        INSTRUCTIONS_KEY,
        if enabled {
            Read::Value(Value::String(GUIDE.into()))
        } else {
            Read::Removed
        },
        |value| value.as_str().map(str::to_string),
        |_, value| value.as_str().map(str::to_string),
        Some("agent() and llm() are no longer available in Code Mode scripts.".into()),
    )
}

/// Returns the child-only structured result tool. Its input schema is stored durably in child metadata.
pub fn structured_output_tool(schema: Value) -> Arc<dyn Tool> {
    Arc::new(StructuredOutputTool(schema))
}

struct StructuredOutputTool(Value);

#[async_trait::async_trait]
impl Tool for StructuredOutputTool {
    fn name(&self) -> &str {
        OUTPUT_TOOL
    }
    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }
    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        ToolDefinition::new(
            OUTPUT_TOOL,
            "Return your final result to the Code Mode script that started you.",
            self.0.clone(),
        )
    }
    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        structured(input.clone(), &self.0).map_err(ToolError::new)?;
        Ok(ToolResult::text("Result recorded and returned to the script.").with_output(input))
    }
}

pub fn output_schema(schema: &Value) -> (Value, bool) {
    let wrapped = schema.get("type").and_then(Value::as_str) != Some("object");
    if wrapped {
        (
            serde_json::json!({"type":"object","properties":{"value":schema},"required":["value"],"additionalProperties":false}),
            true,
        )
    } else {
        (schema.clone(), false)
    }
}

pub fn marker(session_id: &str, schema: Option<&Value>) -> Value {
    match schema {
        Some(schema) => {
            let (schema, wrapped) = output_schema(schema);
            serde_json::json!({"childID":session_id,"structured":true,"schema":schema,"wrapped":wrapped})
        }
        None => serde_json::json!({"childID":session_id,"structured":false}),
    }
}

pub fn structured_result(messages: &[(i64, oc_schema::Message)], schema: &Value) -> Option<Value> {
    let (_, wrapped) = output_schema(schema);
    for (_, message) in messages.iter().rev() {
        let oc_schema::Message::Assistant(assistant) = message else {
            continue;
        };
        for part in assistant.content.iter().rev() {
            let oc_schema::message::AssistantContent::Tool { name, state, .. } = part else {
                continue;
            };
            if name != OUTPUT_TOOL {
                continue;
            }
            if let oc_schema::message::ToolState::Completed { input, .. } = &**state {
                let value = Value::Object(input.clone());
                if structured(value.clone(), &output_schema(schema).0).is_ok() {
                    return Some(if wrapped {
                        value.get("value")?.clone()
                    } else {
                        value
                    });
                }
            }
        }
    }
    None
}

struct Gate {
    permits: Arc<Semaphore>,
    started: AtomicUsize,
    total: usize,
}

impl Gate {
    fn new(concurrency: usize, total: usize) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(concurrency)),
            started: AtomicUsize::new(0),
            total,
        }
    }

    fn start(&self, name: &str) -> Result<(), String> {
        let count = self.started.fetch_add(1, Ordering::Relaxed);
        if count >= self.total {
            self.started.fetch_sub(1, Ordering::Relaxed);
            return Err(format!(
                "{name}() was not started: this script already started {}, the most one run may start.",
                self.total
            ));
        }
        Ok(())
    }
}

struct RunLimits {
    agent: Gate,
    llm: Gate,
    stopped: parking_lot::Mutex<Option<String>>,
    calls: AtomicUsize,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            agent: Gate::new(AGENT_CONCURRENCY, AGENT_TOTAL),
            llm: Gate::new(LLM_CONCURRENCY, LLM_TOTAL),
            stopped: parking_lot::Mutex::new(None),
            calls: AtomicUsize::new(0),
        }
    }
}

/// Creates extension functions for a single Code Mode execution.
pub fn extension(ctx: ToolContext) -> Arc<dyn Extension> {
    let state = Arc::new(RunLimits::default());
    let agent_ctx = ctx.clone();
    let agent_state = state.clone();
    let agent = host_fn_async("agent", 1, move |args| {
        invoke(agent_ctx.clone(), agent_state.clone(), "agent", args)
    });
    let llm_ctx = ctx.clone();
    let llm_state = state;
    let llm = host_fn_async("llm", 1, move |args| {
        invoke(llm_ctx.clone(), llm_state.clone(), "llm", args)
    });
    Arc::new(SimpleExtension {
        name: "agents".into(),
        globals: vec![
            ("agent".into(), function(agent)),
            ("llm".into(), function(llm)),
        ],
    })
}

fn function(value: HostValue) -> Arc<dyn oc_codemode::host::HostFunction> {
    let HostValue::Function(function) = value else {
        unreachable!()
    };
    function
}

fn invoke(
    ctx: ToolContext,
    state: Arc<RunLimits>,
    kind: &'static str,
    args: Vec<HostValue>,
) -> HostCall {
    let parsed = match parse(kind, &args) {
        Ok(value) => value,
        Err(message) => return HostCall::Ready(Err(HostValue::error("TypeError", message))),
    };
    if let Some(schema) = parsed.schema.as_ref()
        && let Err(error) = compile_schema(schema)
    {
        return HostCall::Ready(Err(HostValue::error(
            "TypeError",
            format!("{kind}(): {error}"),
        )));
    }
    let gate = if kind == "agent" {
        &state.agent
    } else {
        &state.llm
    };
    if let Some(previous) = state.stopped.lock().clone() {
        return HostCall::Ready(Err(HostValue::error(
            "Error",
            format!("{kind}() was not started: an earlier call hit a limit ({previous})."),
        )));
    }
    if let Err(error) = gate.start(kind) {
        return HostCall::Ready(Err(HostValue::error("Error", error)));
    }
    let permits = gate.permits.clone();
    let call_state = state.clone();
    let call_id = format!(
        "{}_agents_{}",
        ctx.call_id,
        state.calls.fetch_add(1, Ordering::Relaxed)
    );
    let request = CodeModeAgentRequest {
        session_id: ctx.session_id.clone(),
        message_id: ctx.message_id.clone(),
        call_id,
        prompt: parsed.prompt,
        agent: parsed.agent,
        model: parsed.model,
        effort: parsed.effort,
        system: parsed.system,
        label: parsed.label,
        schema: parsed.schema,
        max_depth: ctx.config.subagent_depth.map(|v| v as usize),
    };
    let host = ctx.host.clone();
    let cancel = ctx.cancel.clone();
    HostCall::Pending(Box::pin(async move {
        let _permit = tokio::select! {
            permit = permits.acquire_owned() => permit.map_err(|_| HostValue::error("Error", "Code Mode agent service is shutting down"))?,
            _ = cancel.cancelled() => return Err(HostValue::error("AbortError", "The Code Mode execution was interrupted.")),
        };
        if let Some(previous) = call_state.stopped.lock().clone() {
            return Err(HostValue::error(
                "Error",
                format!("{kind}() was not started: an earlier call hit a limit ({previous})."),
            ));
        }
        let retries = parsed.retries;
        let mut request = request;
        for attempt in 0..=retries {
            if let Some(previous) = call_state.stopped.lock().clone() {
                return Err(HostValue::error(
                    "Error",
                    format!("{kind}() was not started: an earlier call hit a limit ({previous})."),
                ));
            }
            let result = if kind == "agent" {
                host.code_mode_agent(request.clone(), cancel.clone()).await
            } else {
                host.code_mode_llm(request.clone(), cancel.clone()).await
            };
            match result {
                Ok(value) => {
                    if request.schema.is_none() {
                        return Ok(to_host(value));
                    }
                    match structured(
                        value,
                        request
                            .schema
                            .as_ref()
                            .expect("schema.is_none() returned above"),
                    ) {
                        Ok(value) => return Ok(to_host(value)),
                        Err(error) if attempt < retries => {
                            request.prompt = format!(
                                "{}\n\nYour previous answer did not match the required schema:\n{}\nAnswer again, fixing these.",
                                request.prompt, error
                            )
                        }
                        Err(error) => return Err(HostValue::error("Error", error)),
                    }
                }
                Err(error) => {
                    let lower = error.to_ascii_lowercase();
                    if lower.contains("rate-limit")
                        || lower.contains("rate limit")
                        || lower.contains("quota")
                        || lower.contains("-limit")
                        || lower.contains("429")
                    {
                        *call_state.stopped.lock() = Some(error.clone());
                    }
                    if attempt < retries && call_state.stopped.lock().is_none() {
                        continue;
                    }
                    return Err(HostValue::error("Error", error));
                }
            }
        }
        Err(HostValue::error(
            "Error",
            "The model did not return a value matching the requested schema.",
        ))
    }))
}

struct Parsed {
    prompt: String,
    agent: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    system: Option<String>,
    label: Option<String>,
    schema: Option<Value>,
    retries: usize,
}

fn parse(kind: &str, args: &[HostValue]) -> Result<Parsed, String> {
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

fn to_json(value: HostValue) -> Value {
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

fn to_host(value: Value) -> HostValue {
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

fn structured(value: Value, schema: &Value) -> Result<Value, String> {
    let value = if let Value::String(text) = value {
        serde_json::from_str(&text)
            .map_err(|e| format!("Expected JSON matching the schema: {e}"))?
    } else {
        value
    };
    let validator = compile_schema(schema)?;
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .take(9)
        .map(|error| format!("- {}: {}", error.instance_path, error))
        .collect();
    if !errors.is_empty() {
        let mut lines = errors;
        if lines.len() > 8 {
            lines.truncate(8);
            lines.push("- ...and more".into());
        }
        return Err(lines.join("\n"));
    }
    Ok(value)
}

// The complete serialized schema is the key: renamed/redefined $defs cannot reuse an older
// validator. Bound both the number of validators and retained schema-key bytes.
struct SchemaCache {
    entries: std::collections::VecDeque<(String, Arc<jsonschema::Validator>)>,
    bytes: usize,
}

static VALIDATORS: std::sync::LazyLock<parking_lot::Mutex<SchemaCache>> =
    std::sync::LazyLock::new(|| {
        parking_lot::Mutex::new(SchemaCache {
            entries: std::collections::VecDeque::new(),
            bytes: 0,
        })
    });
const VALIDATOR_CAPACITY: usize = 32;
const VALIDATOR_SOURCE_BYTES: usize = 1024 * 1024;

fn compile_schema(schema: &Value) -> Result<Arc<jsonschema::Validator>, String> {
    if !schema.is_object() {
        return Err("schema must be a JSON Schema object.".into());
    }
    let key = serde_json::to_string(schema).expect("JSON schema serializes");
    if let Some((_, validator)) = VALIDATORS.lock().entries.iter().find(|(s, _)| s == &key) {
        return Ok(validator.clone());
    }
    // Compile outside the lock, since validation by other executions must not wait for this work.
    let validator = Arc::new(
        jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .build(schema)
            .map_err(|error| {
                format!("schema is not a JSON Schema this runtime can validate against: {error}")
            })?,
    );
    if key.len() <= VALIDATOR_SOURCE_BYTES {
        let mut cache = VALIDATORS.lock();
        if let Some((_, existing)) = cache.entries.iter().find(|(s, _)| s == &key) {
            return Ok(existing.clone());
        }
        while cache.entries.len() >= VALIDATOR_CAPACITY
            || cache.bytes + key.len() > VALIDATOR_SOURCE_BYTES
        {
            if let Some((oldest, _)) = cache.entries.pop_front() {
                cache.bytes -= oldest.len();
            } else {
                break;
            }
        }
        cache.bytes += key.len();
        cache.entries.push_back((key, validator.clone()));
    }
    Ok(validator)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct MockHost {
        agent_calls: AtomicUsize,
        llm_calls: AtomicUsize,
        response: parking_lot::Mutex<Value>,
    }

    #[async_trait::async_trait]
    impl oc_tools::ToolHost for MockHost {
        async fn ask_permission(
            &self,
            _: oc_tools::host::PermissionRequest,
        ) -> Result<(), oc_tools::host::PermissionError> {
            Ok(())
        }
        async fn code_mode_agent(
            &self,
            _: CodeModeAgentRequest,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<Value, String> {
            self.agent_calls.fetch_add(1, Ordering::Relaxed);
            Ok(self.response.lock().clone())
        }
        async fn code_mode_llm(
            &self,
            _: CodeModeAgentRequest,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<Value, String> {
            self.llm_calls.fetch_add(1, Ordering::Relaxed);
            Ok(self.response.lock().clone())
        }
    }

    fn context(host: Arc<dyn oc_tools::ToolHost>, enabled: bool) -> ToolContext {
        ToolContext {
            automation_id: None,
            session_id: "ses_test_parent".into(),
            message_id: "msg_test".into(),
            call_id: "call_test".into(),
            agent: "build".into(),
            directory: std::env::temp_dir(),
            worktree: std::env::temp_dir(),
            project_id: "project_test".into(),
            workspace_id: None,
            global: Arc::new(oc_util::Global::resolve()),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(oc_tools::tool::ToolConfig {
                codemode_agents: enabled,
                ..Default::default()
            }),
            host,
            codemode: true,
        }
    }

    fn runtime(extension: Option<Arc<dyn Extension>>) -> oc_codemode::codemode::CodeMode {
        oc_codemode::codemode::CodeMode::new(
            Vec::new(),
            Arc::new(oc_codemode::host::NoTools),
            extension.into_iter().collect(),
            Default::default(),
        )
        .unwrap()
    }

    fn result_value(result: oc_codemode::codemode::ExecResult) -> Value {
        match result {
            oc_codemode::codemode::ExecResult::Success { value, .. } => value,
            other => panic!("expected success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn globals_are_absent_until_enabled_and_route_to_host_services() {
        assert_eq!(
            result_value(runtime(None).execute("return typeof llm").await),
            json!("undefined")
        );
        let host = Arc::new(MockHost {
            response: parking_lot::Mutex::new(json!("model answer")),
            ..Default::default()
        });
        let ext = extension(context(host.clone(), true));
        let mode = runtime(Some(ext));
        assert_eq!(
            result_value(mode.execute("return await llm('classify this')").await),
            json!("model answer")
        );
        assert_eq!(
            result_value(mode.execute("return await agent('inspect this')").await),
            json!("model answer")
        );
        assert_eq!(host.llm_calls.load(Ordering::Relaxed), 1);
        assert_eq!(host.agent_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn structured_results_are_checked_against_draft_2020_12_schema() {
        let host = Arc::new(MockHost {
            response: parking_lot::Mutex::new(json!({"ok":true})),
            ..Default::default()
        });
        let mode = runtime(Some(extension(context(host.clone(), true))));
        let schema = "{type:'object',properties:{ok:{type:'boolean'}},required:['ok'],additionalProperties:false}";
        assert_eq!(
            result_value(
                mode.execute(&format!("return await llm('check', {{schema:{schema}}})"))
                    .await
            ),
            json!({"ok":true})
        );
        *host.response.lock() = json!({"ok":"yes"});
        let error = result_value(
            mode.execute(&format!(
                "try {{ await llm('check', {{schema:{schema}}}) }} catch (e) {{ return e.message }}"
            ))
            .await,
        );
        assert!(error.as_str().unwrap().contains("boolean"));
    }

    #[tokio::test]
    async fn structured_output_tool_is_child_schema_bound_and_unwraps_root_values() {
        let original = json!({"type":"array","items":{"type":"integer"}});
        let marker = marker("ses_child", Some(&original));
        assert_eq!(marker["childID"], "ses_child");
        assert_eq!(marker["wrapped"], true);
        let root_schema = marker["schema"].clone();
        let host = Arc::new(MockHost::default());
        let ctx = context(host, true);
        let tool = structured_output_tool(root_schema);
        let definition = tool.definition(&DefinitionContext::default());
        assert_eq!(definition.name, OUTPUT_TOOL);
        assert!(!tool.options().codemode);
        let valid = tool
            .execute(json!({"value":[1,2]}), ctx.clone())
            .await
            .unwrap();
        assert_eq!(valid.output, Some(json!({"value":[1,2]})));
        assert!(tool.execute(json!({"value":["bad"]}), ctx).await.is_err());

        let tool_message: oc_schema::Message = serde_json::from_value(json!({
            "type":"assistant", "id":"msg_child", "time":{"created":1,"completed":2},
            "agent":"general", "model":{"providerID":"test","id":"model"},
            "content":[{"type":"tool","id":"call_out","name":"structured_output","state":{"status":"completed","input":{"value":[1,2]},"content":[{"type":"text","text":"Result recorded"}]},"time":{"created":1,"completed":2}}]
        })).unwrap();
        assert_eq!(
            structured_result(&[(1, tool_message)], &original),
            Some(json!([1, 2]))
        );
    }
    #[test]
    fn validates_schema_objects_arrays_and_required_keys() {
        let schema = json!({"type":"object","properties":{"items":{"type":"array","items":{"type":"string"}}},"required":["items"],"additionalProperties":false});
        assert!(structured(json!({"items":["a"]}), &schema).is_ok());
        assert!(structured(json!({"items":[1]}), &schema).is_err());
        assert!(structured(json!({}), &schema).is_err());
        assert!(structured(json!({"items":[],"other":true}), &schema).is_err());
    }

    #[test]
    fn validates_nested_patterns_and_schema_usage_is_run_scoped() {
        let schema = json!({
            "type":"object", "properties":{"code":{"type":"string","pattern":"^[A-Z]{2}[0-9]+$"}},
            "required":["code"], "additionalProperties":false
        });
        assert!(structured(json!({"code":"AB42"}), &schema).is_ok());
        assert!(structured(json!({"code":"bad"}), &schema).is_err());
        let gate = Gate::new(1, 2);
        assert!(gate.start("llm").is_ok());
        assert!(gate.start("llm").is_ok());
        assert!(gate.start("llm").is_err());
        assert_eq!(Gate::new(1, 1).started.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn rejects_unknown_options_and_invalid_retry_count() {
        assert!(
            parse(
                "agent",
                &[
                    HostValue::String("work".into()),
                    HostValue::Object(vec![("unknown".into(), HostValue::Bool(true))])
                ]
            )
            .is_err()
        );
        assert!(
            parse(
                "llm",
                &[
                    HostValue::String("work".into()),
                    HostValue::Object(vec![("retries".into(), HostValue::Number(4.0))])
                ]
            )
            .is_err()
        );
        assert!(parse("llm", &[HostValue::String(" \n".into())]).is_err());
    }
}

#[cfg(test)]
mod validator_cache_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn identical_schema_reuses_validator_and_changed_definitions_do_not() {
        let first = json!({"type":"object","properties":{"value":{"$ref":"#/$defs/Value"}},"$defs":{"Value":{"type":"string"}}});
        let second = json!({"type":"object","properties":{"value":{"$ref":"#/$defs/Value"}},"$defs":{"Value":{"type":"integer"}}});
        let a = compile_schema(&first).unwrap();
        assert!(Arc::ptr_eq(&a, &compile_schema(&first).unwrap()));
        let b = compile_schema(&second).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(a.is_valid(&json!({"value":"text"})));
        assert!(!b.is_valid(&json!({"value":"text"})));
        assert!(b.is_valid(&json!({"value":42})));
    }
}

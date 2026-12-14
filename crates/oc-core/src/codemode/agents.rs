//! Opt-in `agent()` and `llm()` Code Mode globals.
//!
//! Calls are scoped to one execution: quotas and concurrency permits cannot leak to later scripts.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use oc_codemode::host::{
    Extension, GlobalsExtension, HostCall, HostValue, host_fn_async, with_function_properties,
};
use oc_tools::{
    Tool, ToolContext, ToolDefinition, ToolResult,
    host::{CodeModeAgentRequest, CodeModeWorkerAskRequest, CodeModeWorkerStartRequest},
    tool::{DefinitionContext, ToolError, ToolOptions},
};
use serde_json::Value;
use tokio::sync::Semaphore;

const AGENT_TOTAL: usize = 100;
const LLM_TOTAL: usize = 500;
const AGENT_CONCURRENCY: usize = 16;
const LLM_CONCURRENCY: usize = 32;
const INSTRUCTIONS_KEY: &str = "core/codemode-agents";
static OPEN_WORKERS: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));
pub const METADATA_KEY: &str = "codemodeAgent";
pub const OUTPUT_TOOL: &str = "structured_output";

pub fn open_worker(session_id: &str) {
    OPEN_WORKERS.lock().insert(session_id.to_string());
}

pub fn worker_is_open(session_id: &str) -> bool {
    OPEN_WORKERS.lock().contains(session_id)
}

pub fn close_worker(session_id: &str) {
    OPEN_WORKERS.lock().remove(session_id);
}

const GUIDE: &str = "## agent() and llm() in Code Mode\n\n- `await agent(prompt, { agent?, model?, effort?, label?, schema?, retries? })` starts a subagent and returns its final text, or JSON checked against `schema`.\n- `await llm(prompt, { model?, effort?, system?, schema?, retries? })` makes a single model call without conversation history or tools.\n\nPer script, at most 16 agent calls and 32 llm calls may run concurrently; total caps are 100 agents and 500 model calls. Retries are limited to 0 through 3.\n";
const LLM_ONLY_GUIDE: &str = "## llm() in Code Mode\n\n- `await llm(prompt, { model?, effort?, system?, schema?, retries? })` makes a single model call without conversation history or tools.\n\nPer script, at most 32 llm calls may run concurrently; total cap is 500 model calls. Retries are limited to 0 through 3.\n";

pub fn instruction_source(enabled: bool, can_spawn_agents: bool) -> crate::instructions::Source {
    use crate::instructions::{Read, Source};
    let guide = if can_spawn_agents {
        GUIDE
    } else {
        LLM_ONLY_GUIDE
    };
    Source::new(
        INSTRUCTIONS_KEY,
        if enabled {
            Read::Value(Value::String(guide.into()))
        } else {
            Read::Removed
        },
        |value| value.as_str().map(str::to_string),
        |previous, current| {
            let text = current.as_str()?;
            let dropped_agents = text == LLM_ONLY_GUIDE
                && previous
                    .as_str()
                    .is_some_and(|guide| guide.starts_with("## agent()"));
            Some(if dropped_agents {
                format!(
                    "agent() and agent.start() are no longer available in Code Mode scripts; llm() still is.\n\n{text}"
                )
            } else {
                text.to_string()
            })
        },
        Some(
            "agent(), agent.start() and llm() are no longer available in Code Mode scripts.".into(),
        ),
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
            serde_json::json!({"childID":session_id,"kind":"agent","structured":true,"schema":schema,"wrapped":wrapped})
        }
        None => serde_json::json!({"childID":session_id,"kind":"agent","structured":false}),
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
    handoff_suspended: std::sync::atomic::AtomicBool,
    host: parking_lot::Mutex<Option<Arc<dyn oc_tools::ToolHost>>>,
    workers: parking_lot::Mutex<Vec<String>>,
}

static RUNS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, std::sync::Weak<RunLimits>>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            agent: Gate::new(AGENT_CONCURRENCY, AGENT_TOTAL),
            llm: Gate::new(LLM_CONCURRENCY, LLM_TOTAL),
            stopped: parking_lot::Mutex::new(None),
            calls: AtomicUsize::new(0),
            handoff_suspended: std::sync::atomic::AtomicBool::new(false),
            host: parking_lot::Mutex::new(None),
            workers: parking_lot::Mutex::new(Vec::new()),
        }
    }
}

impl Drop for RunLimits {
    fn drop(&mut self) {
        if self.handoff_suspended.load(Ordering::Acquire) {
            return;
        }
        let Some(host) = self.host.get_mut().clone() else {
            return;
        };
        let workers = std::mem::take(self.workers.get_mut());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for worker in workers {
            let host = host.clone();
            runtime.spawn(async move {
                let _ = host.code_mode_worker_close(&worker).await;
            });
        }
    }
}

/// Creates extension functions for a single Code Mode execution.
pub fn extension(ctx: ToolContext) -> Arc<dyn Extension> {
    let state = Arc::new(RunLimits::default());
    *state.host.lock() = Some(ctx.host.clone());
    RUNS.lock()
        .insert(ctx.call_id.clone(), Arc::downgrade(&state));
    let agent_ctx = ctx.clone();
    let agent_state = state.clone();
    let agent = host_fn_async("agent", 1, move |args| {
        invoke(agent_ctx.clone(), agent_state.clone(), "agent", args)
    });
    let start_ctx = ctx.clone();
    let start_state = state.clone();
    let start = host_fn_async("start", 0, move |args| {
        let parsed = match parse_start(&args) {
            Ok(parsed) => parsed,
            Err(error) => return HostCall::Ready(Err(HostValue::error("TypeError", error))),
        };
        if let Some(previous) = start_state.stopped.lock().clone() {
            return HostCall::Ready(Err(HostValue::error(
                "Error",
                format!("agent.start() was not started: an earlier call hit a limit ({previous})."),
            )));
        }
        if let Err(error) = start_state.agent.start("agent.start") {
            return HostCall::Ready(Err(HostValue::error("Error", error)));
        }
        let host = start_ctx.host.clone();
        let cancel = start_ctx.cancel.clone();
        let call_id = format!(
            "{}_worker_{}",
            start_ctx.call_id,
            start_state.calls.fetch_add(1, Ordering::Relaxed)
        );
        let request = CodeModeWorkerStartRequest {
            session_id: start_ctx.session_id.clone(),
            message_id: start_ctx.message_id.clone(),
            call_id,
            agent: parsed.agent,
            model: parsed.model,
            label: parsed.label,
            max_depth: start_ctx.config.subagent_depth.map(|value| value as usize),
        };
        let worker_ctx = start_ctx.clone();
        let pending_state = start_state.clone();
        HostCall::Pending(Box::pin(async move {
            let child_id = host
                .code_mode_worker_start(request, cancel)
                .await
                .map_err(|error| HostValue::error("Error", error))?;
            pending_state.workers.lock().push(child_id.clone());
            Ok(worker_handle(worker_ctx, child_id, pending_state.clone()))
        }))
    });
    let llm_ctx = ctx.clone();
    let llm_state = state;
    let llm = host_fn_async("llm", 1, move |args| {
        invoke(llm_ctx.clone(), llm_state.clone(), "llm", args)
    });
    let agent = with_function_properties(agent, vec![("start".into(), start)]);
    Arc::new(GlobalsExtension {
        name: "agents".into(),
        modules: vec![],
        globals: vec![("agent".into(), agent), ("llm".into(), llm)],
    })
}

/// Closes workers when the script's execute scope ends, including interruption and failure.
pub async fn close_call_workers(call_id: &str) {
    let state = RUNS
        .lock()
        .remove(call_id)
        .and_then(|state| state.upgrade());
    let Some(state) = state else {
        return;
    };
    if state.handoff_suspended.load(Ordering::Acquire) {
        // A planned handoff leaves the durable child alive. The new server closes worker children if their run does
        // not resume; an ordinary cancellation/terminal failure still reaches the close path below.
        return;
    }
    let host = state.host.lock().clone();
    let workers = std::mem::take(&mut *state.workers.lock());
    let Some(host) = host else {
        return;
    };
    for worker in workers {
        let _ = host.code_mode_worker_close(&worker).await;
        close_worker(&worker);
    }
}

/// Marks this call's Code Mode workers as handoff-owned so dropping the in-process extension does not close them.
pub fn suspend_call_workers(call_id: &str) {
    if let Some(state) = RUNS.lock().get(call_id).and_then(std::sync::Weak::upgrade) {
        state.handoff_suspended.store(true, Ordering::Release);
    }
}

struct StartParsed {
    agent: Option<String>,
    model: Option<String>,
    label: Option<String>,
}

fn parse_start(args: &[HostValue]) -> Result<StartParsed, String> {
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

fn worker_handle(ctx: ToolContext, child_id: String, state: Arc<RunLimits>) -> HostValue {
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let id = HostValue::String(child_id.clone());
    let ask_ctx = ctx.clone();
    let ask_id = child_id.clone();
    let ask_closed = closed.clone();
    let ask_calls = Arc::new(AtomicUsize::new(0));
    let ask_sequence = ask_calls.clone();
    let ask = host_fn_async("ask", 1, move |args| {
        if ask_closed.load(Ordering::Acquire) {
            return HostCall::Ready(Err(HostValue::error(
                "Error",
                format!("Worker {ask_id} is closed."),
            )));
        }
        let parsed = match parse_worker_ask(&args) {
            Ok(parsed) => parsed,
            Err(error) => return HostCall::Ready(Err(HostValue::error("TypeError", error))),
        };
        let retries = parsed.retries;
        let schema = parsed.schema;
        let request_base = CodeModeWorkerAskRequest {
            session_id: ask_ctx.session_id.clone(),
            child_session_id: ask_id.clone(),
            message_id: ask_ctx.message_id.clone(),
            call_id: format!(
                "{}_worker_{}",
                ask_ctx.call_id,
                ask_sequence.fetch_add(1, Ordering::Relaxed)
            ),
            prompt: parsed.message,
            schema: schema.clone(),
            max_depth: ask_ctx.config.subagent_depth.map(|value| value as usize),
        };
        let host = ask_ctx.host.clone();
        let cancel = ask_ctx.cancel.clone();
        HostCall::Pending(Box::pin(async move {
            let mut request = request_base;
            for attempt in 0..=retries {
                if cancel.is_cancelled() {
                    return Err(HostValue::error(
                        "AbortError",
                        "The Code Mode execution was interrupted.",
                    ));
                }
                let value = host
                    .code_mode_worker_ask(request.clone(), cancel.clone())
                    .await
                    .map_err(|error| HostValue::error("Error", error))?;
                let Some(schema) = schema.as_ref() else {
                    return Ok(to_host(value));
                };
                match structured(value.clone(), schema) {
                    Ok(value) => return Ok(to_host(value)),
                    Err(error) if attempt < retries => {
                        request.prompt = format!(
                            "{}\n\nYour previous answer did not match the required schema:\n{}\nAnswer again, fixing these.",
                            request.prompt, error
                        );
                    }
                    Err(error) => return Err(HostValue::error("Error", error)),
                }
            }
            Err(HostValue::error(
                "Error",
                "Worker did not return a value matching the requested schema.",
            ))
        }))
    });
    let jobs_ctx = ctx.clone();
    let jobs_id = child_id.clone();
    let jobs_closed = closed.clone();
    let jobs = host_fn_async("jobs", 0, move |args| {
        if !args.is_empty() {
            return HostCall::Ready(Err(HostValue::error(
                "TypeError",
                "jobs() accepts no arguments.",
            )));
        }
        if jobs_closed.load(Ordering::Acquire) {
            return HostCall::Ready(Err(HostValue::error(
                "Error",
                format!("Worker {jobs_id} is closed."),
            )));
        }
        let host = jobs_ctx.host.clone();
        let child = jobs_id.clone();
        HostCall::Pending(Box::pin(async move {
            let jobs = host
                .code_mode_worker_jobs(&child)
                .await
                .map_err(|error| HostValue::error("Error", error))?;
            Ok(HostValue::Array(
                jobs.into_iter()
                    .map(|job| {
                        HostValue::Object(
                            vec![
                                ("id".into(), HostValue::String(job.id)),
                                ("kind".into(), HostValue::String(job.kind)),
                                ("title".into(), HostValue::String(job.title)),
                                ("status".into(), HostValue::String("running".into())),
                                ("startedAt".into(), HostValue::Number(job.started_at as f64)),
                            ]
                            .into_iter()
                            .chain(
                                job.command
                                    .map(|command| ("command".into(), HostValue::String(command))),
                            )
                            .collect(),
                        )
                    })
                    .collect(),
            ))
        }))
    });
    let stop_ctx = ctx.clone();
    let stop_id = child_id.clone();
    let stop_closed = closed.clone();
    let stop = host_fn_async("stop", 0, move |args| {
        if !args.is_empty() {
            return HostCall::Ready(Err(HostValue::error(
                "TypeError",
                "stop() accepts no arguments.",
            )));
        }
        if stop_closed.load(Ordering::Acquire) {
            return HostCall::Ready(Err(HostValue::error(
                "Error",
                format!("Worker {stop_id} is closed."),
            )));
        }
        let host = stop_ctx.host.clone();
        let child = stop_id.clone();
        HostCall::Pending(Box::pin(async move {
            host.code_mode_worker_stop(&child)
                .await
                .map_err(|error| HostValue::error("Error", error))?;
            Ok(HostValue::Undefined)
        }))
    });
    let close_ctx = ctx;
    let close_id = child_id;
    let close_state = state;
    let close = host_fn_async("close", 0, move |args| {
        if !args.is_empty() {
            return HostCall::Ready(Err(HostValue::error(
                "TypeError",
                "close() accepts no arguments.",
            )));
        }
        if closed.swap(true, Ordering::AcqRel) {
            return HostCall::Ready(Ok(HostValue::Undefined));
        }
        let host = close_ctx.host.clone();
        let child = close_id.clone();
        let state = close_state.clone();
        HostCall::Pending(Box::pin(async move {
            host.code_mode_worker_close(&child)
                .await
                .map_err(|error| HostValue::error("Error", error))?;
            state.workers.lock().retain(|worker| worker != &child);
            Ok(HostValue::Undefined)
        }))
    });
    HostValue::Object(vec![
        ("id".into(), id),
        ("ask".into(), ask),
        ("jobs".into(), jobs),
        ("stop".into(), stop),
        ("close".into(), close),
    ])
}

struct WorkerAskParsed {
    message: String,
    schema: Option<Value>,
    retries: usize,
}

fn parse_worker_ask(args: &[HostValue]) -> Result<WorkerAskParsed, String> {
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
    use oc_tools::host::CodeModeWorkerJob;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    static NEXT_MOCK_WORKER: AtomicUsize = AtomicUsize::new(0);
    static NEXT_MOCK_CALL: AtomicUsize = AtomicUsize::new(0);

    #[derive(Default)]
    struct MockHost {
        agent_calls: AtomicUsize,
        llm_calls: AtomicUsize,
        worker_starts: AtomicUsize,
        worker_asks: AtomicUsize,
        worker_stops: AtomicUsize,
        worker_closes: AtomicUsize,
        worker_id: parking_lot::Mutex<String>,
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

        async fn code_mode_worker_start(
            &self,
            _: CodeModeWorkerStartRequest,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<String, String> {
            self.worker_starts.fetch_add(1, Ordering::Relaxed);
            let id = format!(
                "ses_worker_{}",
                NEXT_MOCK_WORKER.fetch_add(1, Ordering::Relaxed)
            );
            *self.worker_id.lock() = id.clone();
            open_worker(&id);
            Ok(id)
        }

        async fn code_mode_worker_ask(
            &self,
            _: CodeModeWorkerAskRequest,
            _: tokio_util::sync::CancellationToken,
        ) -> Result<Value, String> {
            self.worker_asks.fetch_add(1, Ordering::Relaxed);
            Ok(self.response.lock().clone())
        }

        async fn code_mode_worker_jobs(&self, _: &str) -> Result<Vec<CodeModeWorkerJob>, String> {
            Ok(Vec::new())
        }

        async fn code_mode_worker_stop(&self, _: &str) -> Result<(), String> {
            self.worker_stops.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn code_mode_worker_close(&self, child_id: &str) -> Result<(), String> {
            self.worker_closes.fetch_add(1, Ordering::Relaxed);
            close_worker(child_id);
            Ok(())
        }
    }

    fn context(host: Arc<dyn oc_tools::ToolHost>, enabled: bool) -> ToolContext {
        ToolContext {
            automation_id: None,
            session_id: "ses_test_parent".into(),
            message_id: "msg_test".into(),
            call_id: format!(
                "call_test_{}",
                NEXT_MOCK_CALL.fetch_add(1, Ordering::Relaxed)
            ),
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
    async fn callable_global_can_expose_a_dotted_async_function() {
        let start = oc_codemode::host::host_fn_async("start", 0, |_| {
            HostCall::Ready(Ok(HostValue::String("worker-1".into())))
        });
        let agent = with_function_properties(
            oc_codemode::host::host_fn("agent", 0, |_| HostCall::Ready(Ok(HostValue::Null))),
            vec![("start".into(), start)],
        );
        let extension = Arc::new(GlobalsExtension {
            name: "agents".into(),
            modules: vec![],
            globals: vec![("agent".into(), agent)],
        });
        assert_eq!(
            result_value(
                runtime(Some(extension))
                    .execute("return await agent.start()")
                    .await
            ),
            json!("worker-1")
        );
    }

    #[tokio::test]
    async fn worker_handle_supports_repeated_asks_jobs_stop_and_close() {
        let host = Arc::new(MockHost {
            response: parking_lot::Mutex::new(json!("answer")),
            ..Default::default()
        });
        let mode = runtime(Some(extension(context(host.clone(), true))));
        let result = result_value(mode.execute("const worker = await agent.start({label: 'worker'}); const first = await worker.ask('first'); const second = await worker.ask('second'); const jobs = await worker.jobs(); await worker.stop(); await worker.close(); let closed; try { await worker.ask('after close') } catch (error) { closed = error.message } return [worker.id, first, second, jobs.length, closed]").await);
        let expected_id = host.worker_id.lock().clone();
        assert_eq!(
            result,
            json!([
                expected_id,
                "answer",
                "answer",
                0,
                format!("Worker {} is closed.", expected_id)
            ])
        );
        assert_eq!(host.worker_starts.load(Ordering::Relaxed), 1);
        assert_eq!(host.worker_asks.load(Ordering::Relaxed), 2);
        assert_eq!(host.worker_stops.load(Ordering::Relaxed), 1);
        assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn planned_handoff_keeps_workers_alive_until_restart_cleanup() {
        let host = Arc::new(MockHost::default());
        let ctx = context(host.clone(), true);
        let call_id = ctx.call_id.clone();
        let mode = runtime(Some(extension(ctx)));
        let result = result_value(
            mode.execute("const worker = await agent.start(); return worker.id")
                .await,
        );
        let worker_id = result.as_str().expect("worker id").to_string();
        suspend_call_workers(&call_id);
        close_call_workers(&call_id).await;
        assert_eq!(host.worker_closes.load(Ordering::Relaxed), 0);
        assert!(
            worker_is_open(&worker_id),
            "handoff must not close the durable child early"
        );

        // The next process applies the orphan-worker policy after it cannot rebind a process-local handle.
        <MockHost as oc_tools::ToolHost>::code_mode_worker_close(&host, &worker_id)
            .await
            .unwrap();
        close_worker(&worker_id);
        assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn execute_scope_closes_workers_that_were_not_explicitly_closed() {
        let host = Arc::new(MockHost::default());
        let ctx = context(host.clone(), true);
        let call_id = ctx.call_id.clone();
        let mode = runtime(Some(extension(ctx)));
        let result = result_value(
            mode.execute("const worker = await agent.start(); return worker.id")
                .await,
        );
        assert_eq!(result, json!(host.worker_id.lock().clone()));
        close_call_workers(&call_id).await;
        assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
        assert!(!worker_is_open(&host.worker_id.lock()));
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

#[cfg(test)]
mod instruction_tests {
    use super::*;
    use crate::instructions::{Read, Source};

    fn read(source: &Source) -> Value {
        match &source.read {
            Read::Value(value) => value.clone(),
            _ => panic!("expected guide value"),
        }
    }

    #[test]
    fn permission_limited_guide_keeps_llm_and_announces_agent_removal() {
        let full = instruction_source(true, true);
        let limited = instruction_source(true, false);
        let full_value = read(&full);
        let limited_value = read(&limited);

        let full_text = (full.initial)(&full_value).unwrap();
        let limited_text = (limited.initial)(&limited_value).unwrap();
        assert!(full_text.contains("agent()"));
        assert!(limited_text.contains("llm()"));
        assert!(!limited_text.contains("agent()"));
        let changed = (limited.changed)(&full_value, &limited_value).unwrap();
        assert!(changed.starts_with(
            "agent() and agent.start() are no longer available in Code Mode scripts; llm() still is."
        ));
        assert!(changed.contains("## llm() in Code Mode"));
        assert_eq!(
            (limited.removed)(&limited_value).as_deref(),
            Some("agent(), agent.start() and llm() are no longer available in Code Mode scripts.")
        );
    }
}

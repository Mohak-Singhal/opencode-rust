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

mod parse;
mod schema;

#[cfg(test)]
mod tests;
use parse::{parse, parse_start, parse_worker_ask, to_host};
use schema::compile_schema;
use schema::structured;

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

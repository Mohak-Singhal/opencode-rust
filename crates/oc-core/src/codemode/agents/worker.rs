//! The `agent.start()` worker handle: the ask/close/result surface over a
//! started child session (split from `agents` for size).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oc_codemode::host::{HostCall, HostValue, host_fn_async};
use oc_tools::ToolContext;
use oc_tools::host::CodeModeWorkerAskRequest;

use super::RunLimits;
use super::parse::{parse_worker_ask, to_host};
use super::schema::structured;

pub(super) fn worker_handle(
    ctx: ToolContext,
    child_id: String,
    state: Arc<RunLimits>,
) -> HostValue {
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

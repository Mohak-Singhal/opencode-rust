//! In-process execution: runs a program in a fresh context and settles worker promises and extension completions.

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use objc2_javascript_core::{
    JSContextRef, JSObjectCallAsFunction, JSObjectRef, JSValueIsUndefined, JSValueMakeBoolean,
    JSValueMakeNumber, JSValueRef,
};
use serde_json::Value as Json;
use tokio::runtime::Handle;

use super::convert::host_to_js;
use super::runtime::{JsString, Runtime};
use super::worker::execute_isolated;
use super::{
    Bridge, ExtensionCompletion, Target, WorkerResponse, diagnostic_kind, failure,
    failure_with_kind_and_logs, failure_with_logs,
};
use crate::codemode::{ExecResult, ResolvedLimits, ToolCall, bound_output};
use crate::host::Host;
use crate::interp::errors::DiagnosticKind;
use crate::tool_runtime::{Prepared, ToolRuntime};

pub(crate) fn execute(
    code: &str,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    extensions: Arc<Vec<Arc<dyn crate::host::Extension>>>,
    bindings: Arc<Vec<(String, Json)>>,
    limits: ResolvedLimits,
    custom_globals: Vec<(String, Json)>,
    cancelled: Arc<AtomicBool>,
) -> ExecResult {
    if let Err(error) = crate::codemode::parse_program(code) {
        return ExecResult::Failure {
            error,
            logs: None,
            truncated: false,
            tool_calls: Vec::new(),
        };
    }
    let worker_process = std::env::args_os().any(|arg| arg == "--stdio");
    if !worker_process && extensions.is_empty() {
        return execute_isolated(
            code,
            &prepared,
            &host,
            &bindings,
            &custom_globals,
            limits,
            cancelled,
        );
    }
    if limits.timeout_ms.is_some() {
        return failure(
            "JavaScriptCore timeout execution requires the isolated worker; extension globals are not bridged to that worker yet.",
            Vec::new(),
        );
    }
    if cancelled.load(Ordering::SeqCst) {
        return failure(
            "Execution was cancelled before JavaScriptCore started.",
            Vec::new(),
        );
    }
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return failure(&error, Vec::new()),
    };
    let global = runtime.global();
    let (extension_tx, extension_rx) = mpsc::channel();
    let bridge = Rc::new(Bridge {
        tools: ToolRuntime::new(prepared.clone(), host, limits.max_tool_calls),
        handle: Handle::current(),
        class: runtime.class,
        promise_wrapper: runtime.promise_wrapper,
        worker_process,
        next_rpc_id: Cell::new(1),
        pending_rpc: RefCell::new(std::collections::HashSet::new()),
        pending_extensions: RefCell::new(std::collections::HashSet::new()),
        extension_tx,
        extension_rx: RefCell::new(extension_rx),
        extension_tasks: RefCell::new(Vec::new()),
        cancelled: cancelled.clone(),
        logs: RefCell::new(Vec::new()),
        global,
        pending_creator: runtime.get(global, "__opencode_rs_make_pending") as JSObjectRef,
        promise_settler: runtime.get(global, "__opencode_rs_settle_pending") as JSObjectRef,
        native_promise_settler: runtime.native_promise_settler,
    });
    let crypto_random = runtime.function(bridge.clone(), Target::CryptoRandom);
    if let Err(error) = runtime.set(global, "__opencode_rs_crypto_random", crypto_random) {
        return failure(&error, Vec::new());
    }
    if let Err(error) = runtime.evaluate(include_str!("../jsc_compat.js")) {
        return failure(
            &format!("Unable to initialize JavaScriptCore compatibility globals: {error}"),
            Vec::new(),
        );
    }
    let tools_object = runtime.object();
    for descriptor in prepared.catalog() {
        let segments = descriptor.path.split('.').collect::<Vec<_>>();
        let mut namespace = tools_object;
        for segment in &segments[..segments.len() - 1] {
            let key = match JsString::new(segment) {
                Ok(value) => value,
                Err(error) => return failure(&error, Vec::new()),
            };
            let child = unsafe {
                objc2_javascript_core::JSObjectGetProperty(
                    runtime.context as JSContextRef,
                    namespace,
                    key.0,
                    ptr::null_mut(),
                )
            };
            let child_object = if unsafe {
                JSValueIsUndefined(runtime.context as JSContextRef, child)
            } {
                let child_object = runtime.object();
                if let Err(error) = runtime.set(namespace, segment, child_object as JSValueRef) {
                    return failure(&error, Vec::new());
                }
                child_object
            } else {
                child as JSObjectRef
            };
            namespace = child_object;
        }
        let function = runtime.function(bridge.clone(), Target::Tool(descriptor.path.clone()));
        let function = match runtime.promise_wrap(function) {
            Ok(function) => function,
            Err(error) => return failure(&error, Vec::new()),
        };
        if let Err(error) = runtime.set(namespace, segments[segments.len() - 1], function) {
            return failure(&error, Vec::new());
        }
    }
    if let Err(error) = runtime.set(global, "tools", tools_object as JSValueRef) {
        return failure(&error, Vec::new());
    }
    let search = runtime.function(bridge.clone(), Target::Search);
    if let Err(error) = runtime.set(global, "search", search) {
        return failure(&error, Vec::new());
    }
    let console = runtime.object();
    for method in ["log", "info", "debug", "warn", "error", "dir", "table"] {
        let function = runtime.function(bridge.clone(), Target::Console(method.into()));
        if let Err(error) = runtime.set(console, method, function) {
            return failure(&error, Vec::new());
        }
    }
    if let Err(error) = runtime.set(global, "console", console as JSValueRef) {
        return failure(&error, Vec::new());
    }
    for extension in extensions.iter() {
        for (name, value) in extension.values() {
            match host_to_js(
                runtime.context as JSContextRef,
                &bridge,
                extension.name(),
                &name,
                value,
            ) {
                Ok(value) => {
                    if let Err(error) = runtime.set(global, &name, value) {
                        return failure(&error, Vec::new());
                    }
                }
                Err(error) => return failure(&error, Vec::new()),
            }
        }
    }
    for (name, binding) in bindings.iter() {
        match runtime.json_value(binding) {
            Ok(value) => {
                if let Err(error) = runtime.set(global, name, value) {
                    return failure(&error, Vec::new());
                }
            }
            Err(error) => return failure(&error, Vec::new()),
        }
    }
    for (name, value) in &custom_globals {
        match runtime.json_value(value) {
            Ok(value) => {
                if let Err(error) = runtime.set(global, name, value) {
                    return failure(&error, Vec::new());
                }
            }
            Err(error) => return failure(&error, Vec::new()),
        }
    }
    let wrapped = format!(
        "(() => {{ globalThis.__opencode_rs_result = null; (async () => {{\n'use strict';\n{code}\n}})().then(value => {{ globalThis.__opencode_rs_result = {{ ok: true, value: value === undefined ? null : value }}; }}, error => {{ globalThis.__opencode_rs_result = {{ ok: false, message: error && error.__opencode_rs_kind ? error.message : String(error), kind: error && error.__opencode_rs_kind }}; }}); return undefined; }})()"
    );
    match runtime.evaluate(&wrapped) {
        Ok(_) => {}
        Err(error) => {
            return failure_with_logs(
                &error,
                bridge
                    .tools
                    .calls
                    .borrow()
                    .iter()
                    .cloned()
                    .map(|name| ToolCall { name })
                    .collect(),
                &bridge.logs,
            );
        }
    }
    let result_state = match settle_worker_promises(&runtime, &bridge) {
        Ok(result) => result,
        Err(error) => {
            return failure_with_logs(
                &error,
                bridge
                    .tools
                    .calls
                    .borrow()
                    .iter()
                    .cloned()
                    .map(|name| ToolCall { name })
                    .collect(),
                &bridge.logs,
            );
        }
    };
    if result_state.get("ok") != Some(&Json::Bool(true)) {
        let message = result_state
            .get("message")
            .and_then(Json::as_str)
            .unwrap_or("JavaScript program rejected its top-level Promise.");
        let tool_calls = bridge
            .tools
            .calls
            .borrow()
            .iter()
            .cloned()
            .map(|name| ToolCall { name })
            .collect();
        let kind = result_state
            .get("kind")
            .and_then(Json::as_str)
            .and_then(diagnostic_kind)
            .unwrap_or(DiagnosticKind::ExecutionFailure);
        return failure_with_kind_and_logs(message, kind, tool_calls, &bridge.logs);
    }
    let value = result_state.get("value").cloned().unwrap_or(Json::Null);
    let result = ExecResult::Success {
        value,
        warnings: None,
        logs: if bridge.logs.borrow().is_empty() {
            None
        } else {
            Some(bridge.logs.borrow().clone())
        },
        truncated: false,
        tool_calls: bridge
            .tools
            .calls
            .borrow()
            .iter()
            .cloned()
            .map(|name| ToolCall { name })
            .collect(),
    };
    match limits.max_output_bytes {
        Some(max) => bound_output(result, max),
        None => result,
    }
}

fn settle_worker_promises(runtime: &Runtime, bridge: &Rc<Bridge>) -> Result<Json, String> {
    use std::io::BufRead;

    loop {
        if bridge.cancelled.load(Ordering::SeqCst) {
            for task in bridge.extension_tasks.borrow_mut().drain(..) {
                task.abort();
            }
            bridge.pending_extensions.borrow_mut().clear();
            return Err("Execution was cancelled.".into());
        }
        loop {
            let completion = bridge.extension_rx.borrow_mut().try_recv();
            match completion {
                Ok(completion) => {
                    settle_extension_completion(runtime, bridge, completion)?;
                    runtime.evaluate("void 0")?;
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let value = runtime.get(runtime.global(), "__opencode_rs_result");
        let serialized = runtime.stringify(value)?;
        let result: Json = serde_json::from_str(&serialized).map_err(|error| error.to_string())?;
        if !result.is_null() {
            for task in bridge.extension_tasks.borrow_mut().drain(..) {
                task.abort();
            }
            bridge.pending_extensions.borrow_mut().clear();
            return Ok(result);
        }
        if bridge.pending_rpc.borrow().is_empty() && bridge.pending_extensions.borrow().is_empty() {
            runtime.evaluate("void 0")?;
            let value = runtime.get(runtime.global(), "__opencode_rs_result");
            let serialized = runtime.stringify(value)?;
            let result: Json =
                serde_json::from_str(&serialized).map_err(|error| error.to_string())?;
            if !result.is_null() {
                return Ok(result);
            }
            return Err(
                "JavaScriptCore left the top-level Promise unsettled without pending host work."
                    .into(),
            );
        }
        if bridge.pending_rpc.borrow().is_empty() {
            match bridge
                .extension_rx
                .borrow_mut()
                .recv_timeout(Duration::from_millis(10))
            {
                Ok(completion) => {
                    settle_extension_completion(runtime, bridge, completion)?;
                    runtime.evaluate("void 0")?;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Extension host work stopped without a result.".into());
                }
            }
            continue;
        }
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .take(8 * 1024 * 1024)
            .read_line(&mut line)
            .map_err(|error| format!("Unable to read a host Promise result: {error}"))?;
        let response: WorkerResponse =
            serde_json::from_str(&line).map_err(|error| error.to_string())?;
        if !bridge.pending_rpc.borrow().contains(&response.id) {
            return Err(format!(
                "JavaScriptCore worker received an unknown host Promise id {}.",
                response.id
            ));
        }
        bridge.settle(
            runtime.context as JSContextRef,
            response.id,
            &response.result,
        )?;
        runtime.evaluate("void 0")?;
    }
}

fn settle_extension_completion(
    runtime: &Runtime,
    bridge: &Rc<Bridge>,
    completion: ExtensionCompletion,
) -> Result<(), String> {
    if !bridge.pending_extensions.borrow().contains(&completion.id) {
        return Err(format!(
            "JavaScriptCore received an unknown extension Promise id {}.",
            completion.id
        ));
    }
    let (ok, value) = match completion.result {
        Ok(value) => (
            true,
            host_to_js(
                runtime.context as JSContextRef,
                bridge,
                &completion.extension,
                &completion.name,
                value,
            )?,
        ),
        Err(error) => (
            false,
            host_to_js(
                runtime.context as JSContextRef,
                bridge,
                &completion.extension,
                &completion.name,
                error,
            )?,
        ),
    };
    let mut arguments = [
        unsafe { JSValueMakeNumber(runtime.context as JSContextRef, completion.id as f64) },
        unsafe { JSValueMakeBoolean(runtime.context as JSContextRef, ok) },
        value,
    ];
    let mut exception = ptr::null();
    let settled = unsafe {
        JSObjectCallAsFunction(
            runtime.context as JSContextRef,
            bridge.native_promise_settler,
            bridge.global,
            arguments.len(),
            arguments.as_mut_ptr(),
            &mut exception,
        )
    };
    if settled.is_null() || !exception.is_null() {
        return Err("JavaScriptCore could not settle an extension Promise.".into());
    }
    bridge
        .pending_extensions
        .borrow_mut()
        .remove(&completion.id);
    bridge
        .extension_tasks
        .borrow_mut()
        .retain(|task| !task.is_finished());
    Ok(())
}

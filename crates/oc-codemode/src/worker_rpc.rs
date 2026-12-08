use futures::future::BoxFuture;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::host::{
    CallResult, ExtensionInvocation, Host, HostCall, HostFunction, HostValue, ToolCallError,
    ToolInvocation,
};
use crate::tool_runtime::Prepared;

struct WorkerToolAfter {
    host: Arc<dyn Host>,
    invocation: Option<ToolInvocation>,
}

struct WorkerExtensionAfter {
    host: Arc<dyn Host>,
    invocation: Option<ExtensionInvocation>,
}

impl Drop for WorkerExtensionAfter {
    fn drop(&mut self) {
        if let Some(invocation) = self.invocation.take() {
            self.host
                .extension_after(&invocation, &CallResult::Interrupted);
        }
    }
}

impl Drop for WorkerToolAfter {
    fn drop(&mut self) {
        if let Some(invocation) = self.invocation.take() {
            self.host.tool_after(&invocation, &CallResult::Interrupted);
        }
    }
}

pub(crate) async fn execute_tool_rpc(
    payload: Json,
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
) -> Json {
    let call_id = payload.get("call_id").and_then(Json::as_u64).unwrap_or(0);
    let name = payload
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    let raw_input = if payload.get("undefined") == Some(&Json::Bool(true)) {
        None
    } else {
        payload.get("input").cloned()
    };
    if cancelled.load(Ordering::SeqCst) || deadline.is_some_and(|at| Instant::now() >= at) {
        return json!({"ok":false,"error":"Execution was interrupted.","kind":"ToolFailure"});
    }

    if name == "search" {
        let invocation = ToolInvocation {
            id: call_id,
            name,
            input: raw_input.clone(),
        };
        if let Err(error) = host.tool_before(&invocation).await {
            return json!({"ok":false,"error":error.to_string(),"kind":"ToolFailure"});
        }
        let result = prepared.search_json(raw_input.as_ref());
        let call_result = match &result {
            Ok(value) => CallResult::Success(Some(value.clone())),
            Err(error) => CallResult::Failure(error.clone()),
        };
        host.tool_after(&invocation, &call_result);
        return match result {
            Ok(value) => json!({"ok":true,"has_value":true,"value":value}),
            Err(error) => {
                json!({"ok":false,"error":error,"name":"TypeError","kind":"InvalidToolInput"})
            }
        };
    }

    let Some(definition) = prepared.tool_def(&name) else {
        return json!({"ok":false,"error":format!("Tool '{name}' is not available."),"name":"TypeError","kind":"UnknownTool"});
    };
    let raw_input = match (&raw_input, definition.string_parameter()) {
        (Some(Json::String(value)), Some(parameter)) => Some(json!({(parameter.name): value})),
        _ => raw_input,
    };
    let input = match host.decode_input(&name, raw_input) {
        Ok(input) => input,
        Err(error) => {
            return json!({"ok":false,"error":format!("Invalid input for tool '{name}': {error}"),"name":"TypeError","kind":"InvalidToolInput"});
        }
    };
    let invocation = ToolInvocation {
        id: call_id,
        name: name.clone(),
        input: input.clone(),
    };
    if let Err(error) = host.tool_before(&invocation).await {
        return json!({"ok":false,"error":error.to_string(),"name":"Error","kind":"ToolFailure"});
    }
    let mut after = WorkerToolAfter {
        host: host.clone(),
        invocation: Some(invocation.clone()),
    };
    let call = tokio::select! {
        result = host.call(&name, input) => result,
        _ = cancel_signal(cancelled) => return json!({"ok":false,"error":"Execution was cancelled.","name":"Error","kind":"ToolFailure"}),
        _ = deadline_signal(deadline) => return json!({"ok":false,"error":"Execution timed out.","name":"Error","kind":"TimeoutExceeded"}),
    };
    match call {
        Ok(value) => {
            let value = if definition.output.is_some() {
                value
            } else {
                None
            };
            let call_result = CallResult::Success(value.clone());
            after.invocation.take();
            host.tool_after(&invocation, &call_result);
            json!({"ok":true,"has_value":value.is_some(),"value":value})
        }
        Err(ToolCallError::Failure(error)) => {
            after.invocation.take();
            host.tool_after(&invocation, &CallResult::Failure(error.clone()));
            json!({"ok":false,"error":error,"name":"Error","kind":"ToolFailure"})
        }
        Err(ToolCallError::InvalidOutput(error)) => {
            let message = format!("Invalid output from tool '{name}': {error}");
            after.invocation.take();
            host.tool_after(&invocation, &CallResult::Failure(message.clone()));
            json!({"ok":false,"error":message,"name":"TypeError","kind":"InvalidToolOutput"})
        }
    }
}

pub(crate) async fn execute_extension_rpc(
    payload: Json,
    function: Arc<dyn HostFunction>,
    host: Arc<dyn Host>,
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
    functions: Arc<std::sync::Mutex<crate::bun_host_values::FunctionRegistry>>,
) -> ExtensionRpcResult {
    let call_id = payload.get("call_id").and_then(Json::as_u64).unwrap_or(0);
    let extension = payload
        .get("extension")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    let name = payload
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    let args = match payload.get("args").and_then(Json::as_array) {
        Some(args) => {
            let Ok(registry) = functions.lock() else {
                return ExtensionRpcResult::ready(
                    json!({"ok":false,"error":"Bun Code Mode extension registry was poisoned."}),
                );
            };
            match args
                .iter()
                .map(|value| crate::bun_host_values::decode(value, &registry.functions))
                .collect::<Result<Vec<_>, _>>()
            {
                Ok(args) => args,
                Err(error) => return ExtensionRpcResult::ready(json!({"ok":false,"error":error})),
            }
        }
        None => {
            return ExtensionRpcResult::ready(
                json!({"ok":false,"error":"Bun Code Mode extension arguments were invalid."}),
            );
        }
    };
    if cancelled.load(Ordering::SeqCst) || deadline.is_some_and(|at| Instant::now() >= at) {
        return ExtensionRpcResult::ready(
            json!({"ok":false,"error":"Execution was interrupted.","kind":"ToolFailure"}),
        );
    }
    let invocation = ExtensionInvocation {
        id: call_id,
        extension,
        name,
        args: args.clone(),
    };
    let before = tokio::select! {
        result = host.extension_before(&invocation) => result,
        _ = cancel_signal(cancelled.clone()) => return ExtensionRpcResult::ready(json!({"ok":false,"error":"Execution was cancelled.","kind":"ToolFailure"})),
        _ = deadline_signal(deadline) => return ExtensionRpcResult::ready(json!({"ok":false,"error":"Execution timed out.","kind":"TimeoutExceeded"})),
    };
    if let Err(error) = before {
        let encoded = encode_extension_value(&error, &functions);
        return ExtensionRpcResult::ready(json!({"ok":false,"error":encoded}));
    }
    let mut after = WorkerExtensionAfter {
        host: host.clone(),
        invocation: Some(invocation.clone()),
    };
    let called = function.call(args);
    let called = match called {
        HostCall::Pending(work) if !function.asynchronous() => {
            let pending_functions = functions.clone();
            let pending_host = host.clone();
            let pending_invocation = invocation.clone();
            let pending = Box::pin(async move {
                let mut after = after;
                let result = tokio::select! {
                    result = work => result,
                    _ = cancel_signal(cancelled) => return json!({"ok":false,"error":"Execution was cancelled.","kind":"ToolFailure"}),
                    _ = deadline_signal(deadline) => return json!({"ok":false,"error":"Execution timed out.","kind":"TimeoutExceeded"}),
                };
                after.invocation.take();
                match result {
                    Ok(value) => {
                        pending_host
                            .extension_after(&pending_invocation, &CallResult::Success(None));
                        let value = encode_extension_value(&value, &pending_functions);
                        json!({"ok":true,"value":value})
                    }
                    Err(error) => {
                        pending_host.extension_after(
                            &pending_invocation,
                            &CallResult::Failure(format!("{error:?}")),
                        );
                        let error = encode_extension_value(&error, &pending_functions);
                        json!({"ok":false,"error":error})
                    }
                }
            }) as BoxFuture<'static, Json>;
            return ExtensionRpcResult {
                immediate: json!({"ok":true,"pending":true}),
                pending: Some(pending),
            };
        }
        called => called,
    };
    let result = tokio::select! {
        result = async move {
            match called {
                HostCall::Ready(result) => result,
                HostCall::Pending(work) | HostCall::Block(work) => work.await,
            }
        } => result,
        _ = cancel_signal(cancelled) => return ExtensionRpcResult::ready(json!({"ok":false,"error":"Execution was cancelled.","kind":"ToolFailure"})),
        _ = deadline_signal(deadline) => return ExtensionRpcResult::ready(json!({"ok":false,"error":"Execution timed out.","kind":"TimeoutExceeded"})),
    };
    after.invocation.take();
    match result {
        Ok(value) => {
            host.extension_after(&invocation, &CallResult::Success(None));
            let value = encode_extension_value(&value, &functions);
            ExtensionRpcResult::ready(json!({"ok":true,"value":value}))
        }
        Err(error) => {
            host.extension_after(&invocation, &CallResult::Failure(format!("{error:?}")));
            let error = encode_extension_value(&error, &functions);
            ExtensionRpcResult::ready(json!({"ok":false,"error":error}))
        }
    }
}


/// Serves `store_get` / `store_put_batch` RPCs from the worker's session store
/// (leaf-1.2.3): the worker stages blob writes locally and flushes live ones
/// here; reads fault through to the tracked SQLite-backed store.
pub(crate) fn execute_store_rpc(
    method: &str,
    payload: &Json,
    store: &dyn crate::repl::SessionStore,
) -> Json {
    match method {
        "store_get" => {
            let hash = payload
                .get("hash")
                .and_then(Json::as_str)
                .unwrap_or_default();
            match store.get(hash) {
                Ok(bytes) => json!({"ok":true,"data":b64(&bytes)}),
                Err(error) => json!({"ok":false,"error":error}),
            }
        }
        "store_put_batch" => {
            let mut failed = String::new();
            if let Some(entries) = payload.get("entries").and_then(Json::as_array) {
                for entry in entries {
                    let hash = entry.get("hash").and_then(Json::as_str).unwrap_or_default();
                    let bytes: Vec<u8> = entry
                        .get("bytes")
                        .and_then(Json::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()))
                                .collect()
                        })
                        .unwrap_or_default();
                    let stored = store.put(&bytes);
                    if stored != hash {
                        failed = format!("store hash mismatch for {hash}");
                    }
                }
            }
            if failed.is_empty() {
                json!({"ok":true})
            } else {
                json!({"ok":false,"error":failed})
            }
        }
        _ => json!({"ok":false,"error":format!("unknown store method '{method}'")}),
    }
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) struct ExtensionRpcResult {
    pub(crate) immediate: Json,
    pub(crate) pending: Option<BoxFuture<'static, Json>>,
}

pub(crate) fn execute_extension_getter(
    payload: Json,
    functions: &Arc<std::sync::Mutex<crate::bun_host_values::FunctionRegistry>>,
) -> Json {
    let id = payload.get("getter_id").and_then(Json::as_u64).unwrap_or(0);
    let getter = match functions.lock() {
        Ok(registry) => registry.getters.get(&id).cloned(),
        Err(_) => None,
    };
    let Some(getter) = getter else {
        return json!({"ok":false,"error":"Bun Code Mode called an unknown extension getter."});
    };
    let value = getter();
    let encoded = match functions.lock() {
        Ok(mut registry) => {
            let crate::bun_host_values::FunctionRegistry {
                functions,
                getters,
                next_id,
            } = &mut *registry;
            crate::bun_host_values::encode(&value, functions, getters, next_id)
        }
        Err(_) => {
            return json!({"ok":false,"error":"Bun Code Mode extension registry was poisoned."});
        }
    };
    json!({"ok":true,"value":encoded})
}

impl ExtensionRpcResult {
    fn ready(immediate: Json) -> Self {
        Self {
            immediate,
            pending: None,
        }
    }
}

fn encode_extension_value(
    value: &HostValue,
    functions: &Arc<std::sync::Mutex<crate::bun_host_values::FunctionRegistry>>,
) -> Json {
    match functions.lock() {
        Ok(mut registry) => {
            let crate::bun_host_values::FunctionRegistry {
                functions,
                getters,
                next_id,
            } = &mut *registry;
            crate::bun_host_values::encode(value, functions, getters, next_id)
        }
        Err(_) => {
            json!({"$opencode-rs":"error","value":{"name":"Error","message":"Bun Code Mode extension registry was poisoned.","fields":[]}})
        }
    }
}

async fn cancel_signal(cancelled: Arc<AtomicBool>) {
    while !cancelled.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn deadline_signal(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
    } else {
        std::future::pending::<()>().await;
    }
}

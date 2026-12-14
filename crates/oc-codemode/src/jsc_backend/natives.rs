//! Native callbacks installed in the JavaScriptCore context: tools, search, crypto, console, input, and extensions.

use std::ffi::CString;
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use objc2_javascript_core::{
    JSContextRef, JSObjectCallAsFunction, JSObjectGetPrivate, JSObjectRef,
    JSStringCreateWithUTF8CString, JSStringRelease, JSValueIsUndefined, JSValueMakeNumber,
    JSValueMakeString, JSValueMakeUndefined, JSValueRef,
};
use rand::RngCore;
use serde_json::{Value as Json, json};

use super::convert::{host_to_js, host_to_json, js_to_host, json_to_js};
use super::runtime::stringify_value;
use super::{
    Bridge, ExtensionCompletion, FunctionData, MAX_CRYPTO_RANDOM_BYTES, Target, WorkerMessage,
};
use crate::host::{
    CallResult, ExtensionInvocation, Host, HostCall, HostFunction, HostValue, ToolCallError,
    ToolInvocation,
};

// SAFETY: JavaScriptCore calls this finalizer once per collected object of the class created in `Runtime::new`, with that object as `object`. Callers must pass such an object.
pub(super) unsafe extern "C-unwind" fn finalize_native(object: JSObjectRef) {
    // SAFETY: `object` is the live object being finalized; its private data was set by `JSObjectMake` to a leaked `Box<FunctionData>` or null.
    let data = unsafe { JSObjectGetPrivate(object) } as *mut FunctionData;
    if !data.is_null() {
        // SAFETY: the pointer came from `Box::into_raw` in `Runtime::function` or `host_to_js` and is freed only here, once, when the object is finalized.
        drop(unsafe { Box::from_raw(data) });
    }
}

// SAFETY: JavaScriptCore calls this as the class `callAsFunction` hook with a live `context`, the called `function` object, and `argument_count` valid refs behind `arguments`. Callers must uphold that contract.
pub(super) unsafe extern "C-unwind" fn call_native(
    context: JSContextRef,
    function: JSObjectRef,
    _this_object: JSObjectRef,
    argument_count: usize,
    arguments: *mut JSValueRef,
    exception: *mut JSValueRef,
) -> JSValueRef {
    // SAFETY: `function` is a live object of the host class, so its private data is a `FunctionData` pointer or null.
    let data = unsafe { JSObjectGetPrivate(function) } as *mut FunctionData;
    if data.is_null() {
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
        return unsafe { JSValueMakeUndefined(context) };
    }
    // SAFETY: `data` is non-null and points to the `FunctionData` boxed for this object, which stays alive while the object is being called.
    let data = unsafe { &*data };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call_bridge(context, data, argument_count, arguments)
    })) {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => {
            let text = CString::new(message).unwrap_or_else(|_| {
                CString::new("Host call failed.").expect("the literal has no NUL byte")
            });
            // SAFETY: `text` is a NUL-terminated CString that outlives the call.
            let js_string = unsafe { JSStringCreateWithUTF8CString(text.as_ptr()) };
            // SAFETY: `context` is the live context JavaScriptCore passed to this callback, and `js_string` was just created and is still live.
            let value = unsafe { JSValueMakeString(context, js_string) };
            // SAFETY: `js_string` was created above and is released exactly once, here.
            unsafe { JSStringRelease(js_string) };
            if !exception.is_null() {
                // SAFETY: JavaScriptCore passes `exception` as a valid out-pointer, or null; the null case is checked above.
                unsafe { *exception = value };
            }
            // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
            unsafe { JSValueMakeUndefined(context) }
        }
        Err(_) => {
            if !exception.is_null() {
                // SAFETY: the C string literal is NUL-terminated and static.
                let text = unsafe {
                    JSStringCreateWithUTF8CString(c"JavaScriptCore host callback failed.".as_ptr())
                };
                // SAFETY: `context` is the live context JavaScriptCore passed to this callback, `text` was just created, and `exception` was checked non-null above.
                unsafe { *exception = JSValueMakeString(context, text) };
                // SAFETY: `text` was created above and is released exactly once, here.
                unsafe { JSStringRelease(text) };
            }
            // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
            unsafe { JSValueMakeUndefined(context) }
        }
    }
}

fn call_bridge(
    context: JSContextRef,
    data: &FunctionData,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    match &data.target {
        Target::Tool(name) => call_tool(context, &data.bridge, name, argument_count, arguments),
        Target::Search => call_search(context, &data.bridge, argument_count, arguments),
        Target::CryptoRandom => {
            call_crypto_random(context, &data.bridge, argument_count, arguments)
        }
        Target::Console(method) => {
            call_console(context, &data.bridge, method, argument_count, arguments)
        }
        Target::Extension {
            extension,
            name,
            function,
        } => call_extension(
            context,
            &data.bridge,
            extension,
            name,
            function,
            argument_count,
            arguments,
        ),
    }
}

fn call_tool(
    context: JSContextRef,
    bridge: &Bridge,
    name: &str,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    let input = call_input(context, name, argument_count, arguments)?;
    let mut calls = bridge.tools.calls.borrow_mut();
    if let Some(max) = bridge.tools.max_tool_calls
        && calls.len() >= max
    {
        return Err(format!("Execution exceeded its tool-call limit of {max}."));
    }
    calls.push(name.to_string());
    drop(calls);
    if bridge.worker_process {
        let id = bridge.tools.next_call_id();
        let undefined = input.is_none();
        return bridge.queue_rpc(
            context,
            "tool_execute",
            json!({"call_id":id,"name":name,"input":input,"undefined":undefined}),
        );
    }
    let def = bridge
        .tools
        .prepared
        .tool_def(name)
        .ok_or_else(|| format!("Tool '{name}' is not available."))?;
    let input = bridge
        .tools
        .host
        .decode_input(name, input)
        .map_err(|message| format!("Invalid input for tool '{name}': {message}"))?;
    let invocation = ToolInvocation {
        id: bridge.tools.next_call_id(),
        name: name.to_string(),
        input: input.clone(),
    };
    bridge
        .handle
        .block_on(bridge.tools.host.tool_before(&invocation))
        .map_err(|error| error.to_string())?;
    let result = bridge
        .handle
        .block_on(bridge.tools.host.call(name, input))
        .map(|value| if def.output.is_some() { value } else { None });
    let call_result = match &result {
        Ok(value) => CallResult::Success(value.clone()),
        Err(ToolCallError::Failure(message)) => CallResult::Failure(message.clone()),
        Err(ToolCallError::InvalidOutput(message)) => {
            CallResult::Failure(format!("Invalid output from tool '{name}': {message}"))
        }
    };
    bridge.tools.host.tool_after(&invocation, &call_result);
    match result {
        Ok(Some(value)) => json_to_js(context, &value),
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
        Ok(None) => Ok(unsafe { JSValueMakeUndefined(context) }),
        Err(ToolCallError::Failure(message)) => Err(message),
        Err(ToolCallError::InvalidOutput(message)) => {
            Err(format!("Invalid output from tool '{name}': {message}"))
        }
    }
}

fn call_search(
    context: JSContextRef,
    bridge: &Bridge,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    let input = call_input(context, "search", argument_count, arguments)?;
    let input = match input {
        Some(Json::String(query)) => Some(json!({ "query": query })),
        other => other,
    };
    let mut calls = bridge.tools.calls.borrow_mut();
    if let Some(max) = bridge.tools.max_tool_calls
        && calls.len() >= max
    {
        return Err(format!("Execution exceeded its tool-call limit of {max}."));
    }
    calls.push("search".to_string());
    drop(calls);
    if bridge.worker_process {
        let id = bridge.tools.next_call_id();
        let undefined = input.is_none();
        return bridge.call_rpc_sync(
            context,
            "tool_execute",
            json!({"call_id":id,"name":"search","input":input,"undefined":undefined}),
        );
    }
    let invocation = ToolInvocation {
        id: bridge.tools.next_call_id(),
        name: "search".to_string(),
        input: input.clone(),
    };
    bridge
        .handle
        .block_on(bridge.tools.host.tool_before(&invocation))
        .map_err(|error| error.to_string())?;
    let result = bridge.tools.prepared.search_json(input.as_ref()).map(Some);
    let call_result = match &result {
        Ok(value) => CallResult::Success(value.clone()),
        Err(message) => CallResult::Failure(message.clone()),
    };
    bridge.tools.host.tool_after(&invocation, &call_result);
    match result {
        Ok(Some(value)) => json_to_js(context, &value),
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
        Ok(None) => Ok(unsafe { JSValueMakeUndefined(context) }),
        Err(message) => Err(message),
    }
}

fn call_crypto_random(
    context: JSContextRef,
    bridge: &Bridge,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    if argument_count != 1 {
        return Err("crypto random byte request expects one length argument.".into());
    }
    let input = call_input(
        context,
        "crypto random byte request",
        argument_count,
        arguments,
    )?;
    let length = input
        .and_then(|value| value.as_u64())
        .and_then(|value| usize::try_from(value).ok())
        .filter(|length| *length <= MAX_CRYPTO_RANDOM_BYTES)
        .ok_or_else(|| {
            format!(
                "crypto random byte request must be an integer from 0 to {MAX_CRYPTO_RANDOM_BYTES}."
            )
        })?;
    if bridge.worker_process {
        return bridge.call_rpc_sync(context, "crypto_random", json!({"length": length}));
    }
    let mut bytes = vec![0; length];
    rand::rng().fill_bytes(&mut bytes);
    json_to_js(context, &json!(bytes))
}

fn call_console(
    context: JSContextRef,
    bridge: &Bridge,
    method: &str,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    let mut values = Vec::with_capacity(argument_count);
    for index in 0..argument_count {
        // SAFETY: JavaScriptCore passes `arguments` as an array of `argument_count` valid refs, and the loop index is below the count.
        let value = unsafe { *arguments.add(index) };
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback, and `value` was read from the arguments of the same call.
        if unsafe { JSValueIsUndefined(context, value) } {
            values.push("undefined".to_string());
            continue;
        }
        let rendered = stringify_value(context, value).unwrap_or_else(|_| "null".into());
        values.push(match serde_json::from_str::<String>(&rendered) {
            Ok(string) => string,
            Err(_) => rendered,
        });
    }
    let line = if method == "dir" {
        values
            .first()
            .cloned()
            .unwrap_or_else(|| "undefined".into())
    } else {
        let prefix = match method {
            "warn" => "[warn] ",
            "error" => "[error] ",
            "debug" => "[debug] ",
            _ => "",
        };
        format!("{prefix}{}", values.join(" "))
    };
    bridge.logs.borrow_mut().push(line.clone());
    if bridge.worker_process {
        use std::io::Write;
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(&mut stdout, &WorkerMessage::Log { line })
            .map_err(|error| error.to_string())?;
        stdout.write_all(b"\n").map_err(|error| error.to_string())?;
        stdout.flush().map_err(|error| error.to_string())?;
    }
    // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making an undefined value has no other preconditions.
    Ok(unsafe { JSValueMakeUndefined(context) })
}

fn call_input(
    context: JSContextRef,
    name: &str,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<Option<Json>, String> {
    if argument_count == 0 {
        return Ok(Some(json!({})));
    }
    if argument_count != 1 {
        return Err(format!("Tool '{name}' expects at most one input object."));
    }
    // SAFETY: `argument_count == 1` was checked above, so `arguments` points to one valid ref.
    let argument = unsafe { *arguments };
    // SAFETY: `context` is the live context JavaScriptCore passed to this callback, and `argument` was read from the arguments of the same call.
    if unsafe { JSValueIsUndefined(context, argument) } {
        Ok(None)
    } else {
        let input = stringify_value(context, argument)?;
        serde_json::from_str(&input)
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

fn call_extension(
    context: JSContextRef,
    bridge: &Rc<Bridge>,
    extension: &str,
    name: &str,
    function: &Arc<dyn HostFunction>,
    argument_count: usize,
    arguments: *mut JSValueRef,
) -> Result<JSValueRef, String> {
    let mut host_args = Vec::with_capacity(argument_count);
    for index in 0..argument_count {
        // SAFETY: JavaScriptCore passes `arguments` as an array of `argument_count` valid refs, and the loop index is below the count.
        let value = unsafe { *arguments.add(index) };
        host_args.push(js_to_host(context, value)?);
    }
    if function.asynchronous() {
        let id = bridge.next_rpc_id.get();
        bridge.next_rpc_id.set(id.wrapping_add(1));
        bridge.pending_extensions.borrow_mut().insert(id);
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback; making a number has no other preconditions.
        let mut id_value = unsafe { JSValueMakeNumber(context, id as f64) };
        let mut exception = ptr::null();
        // SAFETY: `context` is the live context JavaScriptCore passed to this callback; `bridge.pending_creator` and `bridge.global` are objects of that context kept by the bridge, `id_value` is a live local matching the count of 1, and `exception` is a valid out-pointer.
        let promise = unsafe {
            JSObjectCallAsFunction(
                context,
                bridge.pending_creator,
                bridge.global,
                1,
                &mut id_value,
                &mut exception,
            )
        };
        if promise.is_null() || !exception.is_null() {
            bridge.pending_extensions.borrow_mut().remove(&id);
            return Err("JavaScriptCore could not create an extension Promise.".into());
        }
        let host = bridge.tools.host.clone();
        let function = function.clone();
        let invocation = ExtensionInvocation {
            id: bridge.tools.next_call_id(),
            extension: extension.to_string(),
            name: name.to_string(),
            args: host_args.clone(),
        };
        let tx = bridge.extension_tx.clone();
        let ext = extension.to_string();
        let global_name = name.to_string();
        let future_extension = async move {
            let result = match host.extension_before(&invocation).await {
                Err(error) => Err(error),
                Ok(()) => {
                    let mut after = ExtensionAfterGuard::new(host.clone(), invocation.clone());
                    let called = function.call(host_args);
                    let result = match called {
                        HostCall::Ready(result) => result,
                        HostCall::Pending(work) | HostCall::Block(work) => work.await,
                    };
                    after.finish(&result);
                    result
                }
            };
            let _ = tx.send(ExtensionCompletion {
                id,
                extension: ext,
                name: global_name,
                result,
            });
        };
        let task = bridge.handle.spawn(future_extension);
        bridge.extension_tasks.borrow_mut().push(task);
        return Ok(promise as JSValueRef);
    }
    let invocation = ExtensionInvocation {
        id: bridge.tools.next_call_id(),
        extension: extension.to_string(),
        name: name.to_string(),
        args: host_args.clone(),
    };
    if let Err(error) = bridge
        .handle
        .block_on(bridge.tools.host.extension_before(&invocation))
    {
        return Err(host_error_text(&error));
    }
    let result = match function.call(host_args) {
        HostCall::Ready(result) => result,
        HostCall::Pending(future) | HostCall::Block(future) => bridge.handle.block_on(future),
    };
    let call_result = match &result {
        Ok(value) => CallResult::Success(Some(host_to_json(value).unwrap_or(Json::Null))),
        Err(error) => CallResult::Failure(host_error_text(error)),
    };
    bridge.tools.host.extension_after(&invocation, &call_result);
    match result {
        Ok(value) => host_to_js(context, bridge, extension, name, value),
        Err(error) => Err(host_error_text(&error)),
    }
}

struct ExtensionAfterGuard {
    host: Arc<dyn Host>,
    invocation: Option<ExtensionInvocation>,
}

impl ExtensionAfterGuard {
    pub(super) fn new(host: Arc<dyn Host>, invocation: ExtensionInvocation) -> Self {
        Self {
            host,
            invocation: Some(invocation),
        }
    }

    fn finish(&mut self, result: &Result<HostValue, HostValue>) {
        if let Some(invocation) = self.invocation.take() {
            let observed = match result {
                Ok(_) => CallResult::Success(None),
                Err(error) => CallResult::Failure(format!("{error:?}")),
            };
            self.host.extension_after(&invocation, &observed);
        }
    }
}

impl Drop for ExtensionAfterGuard {
    fn drop(&mut self) {
        if let Some(invocation) = self.invocation.take() {
            self.host
                .extension_after(&invocation, &CallResult::Interrupted);
        }
    }
}

pub(super) fn host_error_text(value: &HostValue) -> String {
    match value {
        HostValue::String(message) => message.clone(),
        HostValue::Error { name, message, .. } if name.is_empty() => message.clone(),
        HostValue::Error { name, message, .. } => format!("{name}: {message}"),
        other => format!("{other:?}"),
    }
}

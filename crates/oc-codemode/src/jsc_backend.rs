use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::ptr;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use objc2_javascript_core::{
    JSClassCreate, JSClassRef, JSClassRelease, JSContextRef, JSEvaluateScript,
    JSGlobalContextCreate, JSGlobalContextRef, JSGlobalContextRelease, JSObjectCallAsFunction,
    JSObjectGetPrivate, JSObjectMake, JSObjectMakeArray, JSObjectMakeDate, JSObjectMakeError,
    JSObjectMakeRegExp, JSObjectRef, JSObjectSetProperty, JSStringCreateWithUTF8CString,
    JSStringGetMaximumUTF8CStringSize, JSStringGetUTF8CString, JSStringRef, JSStringRelease,
    JSValueCreateJSONString, JSValueIsUndefined, JSValueMakeBoolean, JSValueMakeFromJSONString,
    JSValueMakeNumber, JSValueMakeString, JSValueMakeUndefined, JSValueRef,
    kJSClassDefinitionEmpty,
};
use rand::RngCore;
use serde_json::{Value as Json, json};
use tokio::runtime::Handle;

const MAX_CRYPTO_RANDOM_BYTES: usize = 1_048_576;

use crate::codemode::{ExecResult, ResolvedLimits, ToolCall, bound_output};
use crate::host::{
    CallResult, ExtensionInvocation, Host, HostCall, HostFunction, HostKey, HostProperty,
    HostValue, ToolCallError, ToolInvocation,
};
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::tool_runtime::{Prepared, ToolRuntime};
use crate::worker_rpc::execute_tool_rpc;

#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerRequest {
    code: String,
    bindings: Vec<(String, Json)>,
    custom_globals: Vec<(String, Json)>,
    tools: Vec<crate::tool_runtime::ToolEntry>,
    max_tool_calls: Option<usize>,
    max_output_bytes: Option<usize>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WorkerMessage {
    Rpc {
        id: u64,
        method: String,
        payload: Json,
    },
    Log {
        line: String,
    },
    Result {
        result: ExecResult,
    },
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WorkerResponse {
    id: u64,
    result: Json,
}

struct WorkerChild(std::process::Child);

impl std::ops::Deref for WorkerChild {
    type Target = std::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for WorkerChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for WorkerChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

struct Bridge {
    tools: ToolRuntime,
    handle: Handle,
    class: JSClassRef,
    promise_wrapper: JSObjectRef,
    worker_process: bool,
    next_rpc_id: Cell<u64>,
    pending_rpc: RefCell<std::collections::HashSet<u64>>,
    pending_extensions: RefCell<std::collections::HashSet<u64>>,
    extension_tx: mpsc::Sender<ExtensionCompletion>,
    extension_rx: RefCell<mpsc::Receiver<ExtensionCompletion>>,
    extension_tasks: RefCell<Vec<tokio::task::JoinHandle<()>>>,
    cancelled: Arc<AtomicBool>,
    logs: RefCell<Vec<String>>,
    global: JSObjectRef,
    pending_creator: JSObjectRef,
    promise_settler: JSObjectRef,
    native_promise_settler: JSObjectRef,
}

struct ExtensionCompletion {
    id: u64,
    extension: String,
    name: String,
    result: Result<HostValue, HostValue>,
}

impl Bridge {
    fn queue_rpc(
        &self,
        context: JSContextRef,
        method: &str,
        payload: Json,
    ) -> Result<JSValueRef, String> {
        use std::io::Write;

        let id = self.next_rpc_id.get();
        self.next_rpc_id.set(id.wrapping_add(1));
        self.pending_rpc.borrow_mut().insert(id);
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(
            &mut stdout,
            &WorkerMessage::Rpc {
                id,
                method: method.into(),
                payload,
            },
        )
        .map_err(|error| error.to_string())?;
        stdout.write_all(b"\n").map_err(|error| error.to_string())?;
        stdout.flush().map_err(|error| error.to_string())?;

        let mut argument = unsafe { JSValueMakeNumber(context, id as f64) };
        let mut exception = ptr::null();
        let promise = unsafe {
            JSObjectCallAsFunction(
                context,
                self.pending_creator,
                self.global,
                1,
                &mut argument,
                &mut exception,
            )
        };
        if promise.is_null() || !exception.is_null() {
            Err("JavaScriptCore could not create a pending host Promise.".into())
        } else {
            Ok(promise as JSValueRef)
        }
    }

    fn call_rpc_sync(
        &self,
        context: JSContextRef,
        method: &str,
        payload: Json,
    ) -> Result<JSValueRef, String> {
        use std::io::{BufRead, Write};

        let id = self.next_rpc_id.get();
        self.next_rpc_id.set(id.wrapping_add(1));
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer(
            &mut stdout,
            &WorkerMessage::Rpc {
                id,
                method: method.into(),
                payload,
            },
        )
        .map_err(|error| error.to_string())?;
        stdout.write_all(b"\n").map_err(|error| error.to_string())?;
        stdout.flush().map_err(|error| error.to_string())?;
        drop(stdout);

        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        let response: WorkerResponse =
            serde_json::from_str(&line).map_err(|error| error.to_string())?;
        if response.id != id {
            return Err(format!(
                "JavaScriptCore worker received response {} while waiting for {id}.",
                response.id
            ));
        }
        if response.result.get("ok") != Some(&Json::Bool(true)) {
            return Err(response
                .result
                .get("error")
                .and_then(Json::as_str)
                .unwrap_or("Host call failed.")
                .to_string());
        }
        if response.result.get("has_value") == Some(&Json::Bool(true)) {
            json_to_js(context, response.result.get("value").unwrap_or(&Json::Null))
        } else {
            Ok(unsafe { JSValueMakeUndefined(context) })
        }
    }

    fn settle(&self, context: JSContextRef, id: u64, result: &Json) -> Result<(), String> {
        let request_id = id;
        let id = unsafe { JSValueMakeNumber(context, request_id as f64) };
        let result = json_to_js(context, result)?;
        let mut arguments = [id, result];
        let mut exception = ptr::null();
        let value = unsafe {
            JSObjectCallAsFunction(
                context,
                self.promise_settler,
                self.global,
                arguments.len(),
                arguments.as_mut_ptr(),
                &mut exception,
            )
        };
        if value.is_null() || !exception.is_null() {
            Err("JavaScriptCore could not settle a host Promise.".into())
        } else {
            self.pending_rpc.borrow_mut().remove(&request_id);
            Ok(())
        }
    }
}

enum Target {
    Tool(String),
    Search,
    CryptoRandom,
    Console(String),
    Extension {
        extension: String,
        name: String,
        function: Arc<dyn HostFunction>,
    },
}

struct FunctionData {
    bridge: Rc<Bridge>,
    target: Target,
}

struct Runtime {
    context: JSGlobalContextRef,
    class: JSClassRef,
    promise_wrapper: JSObjectRef,
    native_promise_settler: JSObjectRef,
}

impl Runtime {
    fn new() -> Result<Self, String> {
        let context = unsafe { JSGlobalContextCreate(ptr::null_mut()) };
        if context.is_null() {
            return Err("JavaScriptCore could not create a global context.".into());
        }
        let mut definition = unsafe { kJSClassDefinitionEmpty };
        definition.callAsFunction = Some(call_native);
        definition.finalize = Some(finalize_native);
        let class = unsafe { JSClassCreate(&definition) };
        if class.is_null() {
            unsafe { JSGlobalContextRelease(context) };
            return Err("JavaScriptCore could not create the host function class.".into());
        }
        let mut runtime = Self {
            context,
            class,
            promise_wrapper: ptr::null_mut(),
            native_promise_settler: ptr::null_mut(),
        };
        let wrapper = runtime.evaluate(
            "(() => { globalThis.__opencode_rs_pending = new Map(); globalThis.__opencode_rs_make_pending = id => new Promise((resolve, reject) => __opencode_rs_pending.set(id, {resolve, reject})); globalThis.__opencode_rs_settle_pending = (id, result) => { const p = __opencode_rs_pending.get(id); if (!p) return; __opencode_rs_pending.delete(id); if (result.ok) p.resolve(result.has_value ? result.value : undefined); else { const e = new Error(result.error || 'Host call failed.'); if (result.name) e.name = result.name; if (result.kind) e.__opencode_rs_kind = result.kind; p.reject(e); } }; globalThis.__opencode_rs_settle_native = (id, ok, value) => { const p = __opencode_rs_pending.get(id); if (!p) return; __opencode_rs_pending.delete(id); if (ok) p.resolve(value); else p.reject(value); }; return (fn) => (...args) => { try { return Promise.resolve(fn(...args)); } catch (error) { return Promise.reject(error); } }; })()",
        )?;
        runtime.promise_wrapper = wrapper as JSObjectRef;
        runtime.native_promise_settler =
            runtime.get(runtime.global(), "__opencode_rs_settle_native") as JSObjectRef;
        Ok(runtime)
    }

    fn global(&self) -> JSObjectRef {
        unsafe { objc2_javascript_core::JSContextGetGlobalObject(self.context as JSContextRef) }
    }

    fn get(&self, object: JSObjectRef, name: &str) -> JSValueRef {
        let key = JsString::new(name).expect("static JavaScript property name");
        unsafe {
            objc2_javascript_core::JSObjectGetProperty(
                self.context as JSContextRef,
                object,
                key.0,
                ptr::null_mut(),
            )
        }
    }

    fn function(&self, bridge: Rc<Bridge>, target: Target) -> JSValueRef {
        let data = Box::new(FunctionData { bridge, target });
        let object = unsafe {
            JSObjectMake(
                self.context as JSContextRef,
                self.class,
                Box::into_raw(data).cast(),
            )
        };
        object as JSValueRef
    }

    fn promise_wrap(&self, function: JSValueRef) -> Result<JSValueRef, String> {
        wrap_promise(
            self.context as JSContextRef,
            self.promise_wrapper,
            self.global(),
            function,
        )
    }

    fn object(&self) -> JSObjectRef {
        unsafe {
            JSObjectMake(
                self.context as JSContextRef,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    fn set(&self, object: JSObjectRef, key: &str, value: JSValueRef) -> Result<(), String> {
        let key = JsString::new(key)?;
        let mut exception = ptr::null();
        unsafe {
            JSObjectSetProperty(
                self.context as JSContextRef,
                object,
                key.0,
                value,
                0,
                &mut exception,
            );
        }
        if exception.is_null() {
            Ok(())
        } else {
            Err(self
                .stringify(exception)
                .unwrap_or_else(|_| "JavaScriptCore rejected a host property.".into()))
        }
    }

    fn json_value(&self, value: &Json) -> Result<JSValueRef, String> {
        let source = serde_json::to_string(value).map_err(|error| error.to_string())?;
        let source = JsString::new(&source)?;
        let value = unsafe { JSValueMakeFromJSONString(self.context as JSContextRef, source.0) };
        if value.is_null() {
            Err("JavaScriptCore could not create a value from JSON.".into())
        } else {
            Ok(value)
        }
    }

    fn stringify(&self, value: JSValueRef) -> Result<String, String> {
        stringify_value(self.context as JSContextRef, value)
    }

    fn evaluate(&self, source: &str) -> Result<JSValueRef, String> {
        let source = JsString::new(source)?;
        let mut exception = ptr::null();
        let value = unsafe {
            JSEvaluateScript(
                self.context as JSContextRef,
                source.0,
                ptr::null_mut(),
                ptr::null_mut(),
                1,
                &mut exception,
            )
        };
        if !exception.is_null() {
            Err(self
                .stringify(exception)
                .unwrap_or_else(|_| "JavaScriptCore raised an exception.".into()))
        } else if value.is_null() {
            Err("JavaScriptCore returned no value.".into())
        } else {
            Ok(value)
        }
    }
}

fn wrap_promise(
    context: JSContextRef,
    wrapper: JSObjectRef,
    this_object: JSObjectRef,
    function: JSValueRef,
) -> Result<JSValueRef, String> {
    let mut argument = function;
    let mut exception = ptr::null();
    let wrapped = unsafe {
        JSObjectCallAsFunction(
            context,
            wrapper,
            this_object,
            1,
            &mut argument,
            &mut exception,
        )
    };
    if wrapped.is_null() || !exception.is_null() {
        Err("JavaScriptCore could not create a Promise-backed host function.".into())
    } else {
        Ok(wrapped as JSValueRef)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            JSGlobalContextRelease(self.context);
            JSClassRelease(self.class);
        }
    }
}

fn stringify_value(context: JSContextRef, value: JSValueRef) -> Result<String, String> {
    let mut exception = ptr::null();
    let string = unsafe {
        #[allow(deprecated)]
        JSValueCreateJSONString(context, value, 0, &mut exception)
    };
    if !exception.is_null() || string.is_null() {
        return Err("JavaScriptCore could not serialize a result.".into());
    }
    let string = JsString(string);
    let capacity = unsafe { JSStringGetMaximumUTF8CStringSize(string.0) };
    let mut bytes = vec![0u8; capacity];
    let written =
        unsafe { JSStringGetUTF8CString(string.0, bytes.as_mut_ptr().cast(), bytes.len()) };
    if written == 0 {
        return Err("JavaScriptCore could not encode a result as UTF-8.".into());
    }
    bytes.truncate(written - 1);
    String::from_utf8(bytes).map_err(|error| error.to_string())
}

struct JsString(JSStringRef);

impl JsString {
    fn new(value: &str) -> Result<Self, String> {
        let value = CString::new(value).map_err(|error| error.to_string())?;
        let string = unsafe { JSStringCreateWithUTF8CString(value.as_ptr()) };
        if string.is_null() {
            Err("JavaScriptCore could not allocate a script string.".into())
        } else {
            Ok(Self(string))
        }
    }
}

impl Drop for JsString {
    fn drop(&mut self) {
        unsafe { JSStringRelease(self.0) };
    }
}

unsafe extern "C-unwind" fn finalize_native(object: JSObjectRef) {
    let data = unsafe { JSObjectGetPrivate(object) } as *mut FunctionData;
    if !data.is_null() {
        drop(unsafe { Box::from_raw(data) });
    }
}

unsafe extern "C-unwind" fn call_native(
    context: JSContextRef,
    function: JSObjectRef,
    _this_object: JSObjectRef,
    argument_count: usize,
    arguments: *mut JSValueRef,
    exception: *mut JSValueRef,
) -> JSValueRef {
    let data = unsafe { JSObjectGetPrivate(function) } as *mut FunctionData;
    if data.is_null() {
        return unsafe { JSValueMakeUndefined(context) };
    }
    let data = unsafe { &*data };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call_bridge(context, data, argument_count, arguments)
    })) {
        Ok(Ok(value)) => value,
        Ok(Err(message)) => {
            let text = CString::new(message)
                .unwrap_or_else(|_| CString::new("Host call failed.").unwrap());
            let js_string = unsafe { JSStringCreateWithUTF8CString(text.as_ptr()) };
            let value = unsafe { JSValueMakeString(context, js_string) };
            unsafe { JSStringRelease(js_string) };
            if !exception.is_null() {
                unsafe { *exception = value };
            }
            unsafe { JSValueMakeUndefined(context) }
        }
        Err(_) => {
            if !exception.is_null() {
                let text = unsafe {
                    JSStringCreateWithUTF8CString(c"JavaScriptCore host callback failed.".as_ptr())
                };
                unsafe { *exception = JSValueMakeString(context, text) };
                unsafe { JSStringRelease(text) };
            }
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
        let value = unsafe { *arguments.add(index) };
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
    let argument = unsafe { *arguments };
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
        let value = unsafe { *arguments.add(index) };
        host_args.push(js_to_host(context, value)?);
    }
    if function.asynchronous() {
        let id = bridge.next_rpc_id.get();
        bridge.next_rpc_id.set(id.wrapping_add(1));
        bridge.pending_extensions.borrow_mut().insert(id);
        let mut id_value = unsafe { JSValueMakeNumber(context, id as f64) };
        let mut exception = ptr::null();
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
    fn new(host: Arc<dyn Host>, invocation: ExtensionInvocation) -> Self {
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

fn host_error_text(value: &HostValue) -> String {
    match value {
        HostValue::String(message) => message.clone(),
        HostValue::Error { name, message, .. } if name.is_empty() => message.clone(),
        HostValue::Error { name, message, .. } => format!("{name}: {message}"),
        other => format!("{other:?}"),
    }
}

fn js_to_host(context: JSContextRef, value: JSValueRef) -> Result<HostValue, String> {
    if unsafe { JSValueIsUndefined(context, value) } {
        return Ok(HostValue::Undefined);
    }
    let json_text = stringify_value(context, value)?;
    let json: Json = serde_json::from_str(&json_text).map_err(|error| error.to_string())?;
    Ok(json_to_host(json))
}

fn json_to_host(value: Json) -> HostValue {
    match value {
        Json::Null => HostValue::Null,
        Json::Bool(value) => HostValue::Bool(value),
        Json::Number(value) => HostValue::Number(value.as_f64().unwrap_or(f64::NAN)),
        Json::String(value) => HostValue::String(value),
        Json::Array(values) => HostValue::Array(values.into_iter().map(json_to_host).collect()),
        Json::Object(values) => HostValue::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, json_to_host(value)))
                .collect(),
        ),
    }
}

fn host_to_json(value: &HostValue) -> Option<Json> {
    match value {
        HostValue::Undefined | HostValue::Function(_) | HostValue::Unrepresentable(_) => None,
        HostValue::Null => Some(Json::Null),
        HostValue::Bool(value) => Some(Json::Bool(*value)),
        HostValue::Number(value) => serde_json::Number::from_f64(*value).map(Json::Number),
        HostValue::String(value) => Some(Json::String(value.clone())),
        HostValue::Array(values) => Some(Json::Array(
            values
                .iter()
                .map(|value| host_to_json(value).unwrap_or(Json::Null))
                .collect(),
        )),
        HostValue::SparseArray { length, entries } => {
            let mut values = vec![Json::Null; *length];
            for (index, value) in entries {
                if *index < *length {
                    values[*index] = host_to_json(value).unwrap_or(Json::Null);
                }
            }
            Some(Json::Array(values))
        }
        HostValue::Object(values) => Some(Json::Object(
            values
                .iter()
                .filter_map(|(key, value)| host_to_json(value).map(|value| (key.clone(), value)))
                .collect(),
        )),
        HostValue::GetterThrows(value) => host_to_json(value),
        HostValue::Date(value) => Some(json!({"__jsc_date": value})),
        HostValue::RegExp { source, flags } => {
            Some(json!({"__jsc_regexp": source, "flags": flags}))
        }
        HostValue::Url(value) => Some(Json::String(value.clone())),
        HostValue::SearchParams(values) => Some(Json::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), Json::String(value.clone())))
                .collect(),
        )),
        HostValue::Headers(values) => Some(Json::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), Json::String(value.clone())))
                .collect(),
        )),
        HostValue::Map(values) => Some(Json::Array(
            values
                .iter()
                .map(|(key, value)| {
                    Json::Array(vec![
                        host_to_json(key).unwrap_or(Json::Null),
                        host_to_json(value).unwrap_or(Json::Null),
                    ])
                })
                .collect(),
        )),
        HostValue::Set(values) => Some(Json::Array(
            values
                .iter()
                .map(|value| host_to_json(value).unwrap_or(Json::Null))
                .collect(),
        )),
        HostValue::Bytes(values) | HostValue::Buffer(values) => Some(Json::Array(
            values.iter().map(|value| Json::from(*value)).collect(),
        )),
        HostValue::Error {
            name,
            message,
            fields,
            ..
        } => {
            let mut map = serde_json::Map::new();
            map.insert("name".into(), Json::String(name.clone()));
            map.insert("message".into(), Json::String(message.clone()));
            for (key, value) in fields {
                if let Some(value) = host_to_json(value) {
                    map.insert(key.clone(), value);
                }
            }
            Some(Json::Object(map))
        }
        HostValue::Live(values) => Some(Json::Object(
            values
                .iter()
                .filter_map(|(key, property)| {
                    if let HostKey::String(key) = key {
                        let value = match property {
                            HostProperty::Value(value) => host_to_json(value),
                            HostProperty::Getter(getter) => host_to_json(&getter()),
                        }?;
                        Some((key.clone(), value))
                    } else {
                        None
                    }
                })
                .collect(),
        )),
    }
}

fn json_to_js(context: JSContextRef, value: &Json) -> Result<JSValueRef, String> {
    let source = serde_json::to_string(value).map_err(|error| error.to_string())?;
    let source = JsString::new(&source)?;
    let result = unsafe { JSValueMakeFromJSONString(context, source.0) };
    if result.is_null() {
        Err("JavaScriptCore could not decode a host result.".into())
    } else {
        Ok(result)
    }
}

fn host_to_js(
    context: JSContextRef,
    bridge: &Rc<Bridge>,
    extension: &str,
    name: &str,
    value: HostValue,
) -> Result<JSValueRef, String> {
    match value {
        HostValue::Undefined => Ok(unsafe { JSValueMakeUndefined(context) }),
        HostValue::Null => {
            Ok(unsafe { JSValueMakeFromJSONString(context, JsString::new("null")?.0) })
        }
        HostValue::Bool(value) => Ok(unsafe { JSValueMakeBoolean(context, value) }),
        HostValue::Number(value) => Ok(unsafe { JSValueMakeNumber(context, value) }),
        HostValue::String(value) => {
            let value = JsString::new(&value)?;
            Ok(unsafe { JSValueMakeString(context, value.0) })
        }
        HostValue::Function(function) => {
            let asynchronous = function.asynchronous();
            let data = Box::new(FunctionData {
                bridge: bridge.clone(),
                target: Target::Extension {
                    extension: extension.to_string(),
                    name: name.to_string(),
                    function,
                },
            });
            let object = unsafe { JSObjectMake(context, bridge.class, Box::into_raw(data).cast()) };
            let object = object as JSValueRef;
            if asynchronous {
                wrap_promise(
                    context,
                    bridge.promise_wrapper,
                    unsafe { objc2_javascript_core::JSContextGetGlobalObject(context) },
                    object,
                )
            } else {
                Ok(object)
            }
        }
        HostValue::Object(values) => {
            let object = unsafe { JSObjectMake(context, ptr::null_mut(), ptr::null_mut()) };
            for (key, value) in values {
                let value =
                    host_to_js(context, bridge, extension, &format!("{name}.{key}"), value)?;
                set_property(context, object, &key, value, 0)?;
            }
            Ok(object as JSValueRef)
        }
        HostValue::Live(values) => {
            let object = unsafe { JSObjectMake(context, ptr::null_mut(), ptr::null_mut()) };
            for (key, property) in values {
                if let HostKey::String(key) = key {
                    let (value, attributes) = match property {
                        HostProperty::Value(value) => (value, 0),
                        HostProperty::Getter(getter) => (getter(), 2),
                    };
                    let value =
                        host_to_js(context, bridge, extension, &format!("{name}.{key}"), value)?;
                    set_property(context, object, &key, value, attributes)?;
                }
            }
            Ok(object as JSValueRef)
        }
        HostValue::Array(values) => {
            let mut values = values
                .into_iter()
                .map(|value| host_to_js(context, bridge, extension, name, value))
                .collect::<Result<Vec<_>, _>>()?;
            let mut exception = ptr::null();
            let object = unsafe {
                JSObjectMakeArray(context, values.len(), values.as_mut_ptr(), &mut exception)
            };
            if !exception.is_null() || object.is_null() {
                Err("JavaScriptCore could not create a host array.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::SparseArray { length, entries } => {
            let mut values = vec![unsafe { JSValueMakeUndefined(context) }; length];
            for (index, value) in entries {
                if index < length {
                    values[index] = host_to_js(context, bridge, extension, name, value)?;
                }
            }
            let mut exception = ptr::null();
            let object = unsafe {
                JSObjectMakeArray(context, values.len(), values.as_mut_ptr(), &mut exception)
            };
            if !exception.is_null() || object.is_null() {
                Err("JavaScriptCore could not create a host array.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::Date(value) => {
            let mut argument = unsafe { JSValueMakeNumber(context, value) };
            let mut exception = ptr::null();
            let object = unsafe { JSObjectMakeDate(context, 1, &mut argument, &mut exception) };
            if object.is_null() || !exception.is_null() {
                Err("JavaScriptCore could not create a host date.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::RegExp { source, flags } => {
            let source = JsString::new(&source)?;
            let flags = JsString::new(&flags)?;
            let mut arguments = unsafe {
                [
                    JSValueMakeString(context, source.0),
                    JSValueMakeString(context, flags.0),
                ]
            };
            let mut exception = ptr::null();
            let object =
                unsafe { JSObjectMakeRegExp(context, 2, arguments.as_mut_ptr(), &mut exception) };
            if object.is_null() || !exception.is_null() {
                Err("JavaScriptCore could not create a host regular expression.".into())
            } else {
                Ok(object as JSValueRef)
            }
        }
        HostValue::Error {
            name: error_name,
            message,
            ..
        } => {
            let mut argument = unsafe { JSValueMakeString(context, JsString::new(&message)?.0) };
            let mut exception = ptr::null();
            let object = unsafe { JSObjectMakeError(context, 1, &mut argument, &mut exception) };
            if object.is_null() || !exception.is_null() {
                return Err("JavaScriptCore could not create a host error.".into());
            }
            let name_value = unsafe { JSValueMakeString(context, JsString::new(&error_name)?.0) };
            set_property(context, object, "name", name_value, 0)?;
            Ok(object as JSValueRef)
        }
        HostValue::Unrepresentable(description) => Err(format!(
            "{name} produced {description}, which the program cannot hold."
        )),
        HostValue::GetterThrows(value) => Err(host_error_text(&value)),
        other => json_to_js(context, &host_to_json(&other).unwrap_or(Json::Null)),
    }
}

fn set_property(
    context: JSContextRef,
    object: JSObjectRef,
    key: &str,
    value: JSValueRef,
    attributes: u32,
) -> Result<(), String> {
    let key = JsString::new(key)?;
    let mut exception = ptr::null();
    unsafe { JSObjectSetProperty(context, object, key.0, value, attributes, &mut exception) };
    if exception.is_null() {
        Ok(())
    } else {
        Err("JavaScriptCore rejected a host property.".into())
    }
}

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
    if let Err(error) = runtime.evaluate(include_str!("jsc_compat.js")) {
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

fn worker_executable() -> Result<std::path::PathBuf, String> {
    if let Some(path) = std::env::var_os("OPENCODE_RS_CODEMODE_JSC_WORKER") {
        let path = std::path::PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "JavaScriptCore worker does not exist at {}.",
            path.display()
        ));
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    executable
        .ancestors()
        .map(|directory| directory.join("opencode-rs-codemode-jsc-worker"))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            "JavaScriptCore worker executable was not found beside the application.".into()
        })
}

fn execute_isolated(
    code: &str,
    prepared: &Arc<Prepared>,
    host: &Arc<dyn Host>,
    bindings: &[(String, Json)],
    custom_globals: &[(String, Json)],
    limits: ResolvedLimits,
    cancelled: Arc<AtomicBool>,
) -> ExecResult {
    let timeout = Duration::from_millis(limits.timeout_ms.unwrap_or(0));
    let deadline = limits.timeout_ms.map(|_| Instant::now() + timeout);
    let path = match worker_executable() {
        Ok(path) => path,
        Err(error) => return failure(&error, Vec::new()),
    };
    let request = WorkerRequest {
        code: code.to_string(),
        bindings: bindings.to_vec(),
        custom_globals: custom_globals.to_vec(),
        tools: prepared.entries(),
        max_tool_calls: limits.max_tool_calls,
        max_output_bytes: limits.max_output_bytes,
    };
    // JavaScriptCore runs without ambient environment, filesystem writes, or network access.
    // Host capabilities remain in the parent and cross this boundary only through RPC.
    let sandbox = "/usr/bin/sandbox-exec";
    if !std::path::Path::new(sandbox).is_file() {
        return failure(
            "macOS sandbox-exec is required for JavaScriptCore worker isolation.",
            Vec::new(),
        );
    }
    let mut command = Command::new(sandbox);
    command
        .args([
            "-p",
            "(version 1) (allow default) (deny file-write*) (deny network*)",
        ])
        .arg(path)
        .arg("--stdio")
        .env_clear()
        .env("TZ", "UTC")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_worker_cpu_limit(&mut command, worker_cpu_limit_seconds(limits));
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return failure(
                &format!("Unable to start the JavaScriptCore worker: {error}"),
                Vec::new(),
            );
        }
    };
    let mut child = WorkerChild(child);
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failure("JavaScriptCore worker stdin was unavailable.", Vec::new());
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return failure("JavaScriptCore worker stdout was unavailable.", Vec::new());
    };
    if let Err(error) = serde_json::to_writer(&mut stdin, &request)
        .and_then(|_| stdin.write_all(b"\n").map_err(serde_json::Error::io))
    {
        let _ = child.kill();
        let _ = child.wait();
        return failure(
            &format!("Unable to send the program to the JavaScriptCore worker: {error}"),
            Vec::new(),
        );
    }
    let (tx, rx) = mpsc::sync_channel(8);
    let reader = thread::Builder::new()
        .name("codemode-jsc-worker-reader".into())
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.by_ref().take(8 * 1024 * 1024).read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        });
    if reader.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return failure(
            "Unable to start the JavaScriptCore worker reader.",
            Vec::new(),
        );
    }

    let (completed_tx, completed_rx) = mpsc::channel();
    let mut host_tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let handle = Handle::current();
    let mut worker_logs = Vec::new();
    let mut worker_log_bytes = 0usize;
    let mut worker_logs_truncated = false;

    loop {
        if cancelled.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            for task in host_tasks.drain(..) {
                task.abort();
            }
            return failure("Execution was cancelled.", Vec::new());
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let _ = child.kill();
            let _ = child.wait();
            for task in host_tasks.drain(..) {
                task.abort();
            }
            return ExecResult::Failure {
                error: Diagnostic::new(
                    DiagnosticKind::TimeoutExceeded,
                    format!(
                        "Execution timed out after {}ms.",
                        limits.timeout_ms.unwrap_or(0)
                    ),
                ),
                logs: (!worker_logs.is_empty()).then(|| worker_logs.clone()),
                truncated: worker_logs_truncated,
                tool_calls: Vec::new(),
            };
        }
        while let Ok((id, result)) = completed_rx.try_recv() {
            if serde_json::to_writer(&mut stdin, &WorkerResponse { id, result }).is_err()
                || stdin.write_all(b"\n").is_err()
                || stdin.flush().is_err()
            {
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
                return failure("Unable to reply to the JavaScriptCore worker.", Vec::new());
            }
        }
        host_tasks.retain(|task| !task.is_finished());
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => {
                let message = match serde_json::from_str::<WorkerMessage>(&line) {
                    Ok(message) => message,
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return failure(
                            &format!("JavaScriptCore worker sent an invalid message: {error}"),
                            Vec::new(),
                        );
                    }
                };
                match message {
                    WorkerMessage::Log { line } => {
                        let bytes = line.len().saturating_add(1);
                        if limits
                            .max_output_bytes
                            .is_none_or(|max| worker_log_bytes.saturating_add(bytes) <= max)
                        {
                            worker_log_bytes = worker_log_bytes.saturating_add(bytes);
                            worker_logs.push(line);
                        } else {
                            worker_logs_truncated = true;
                        }
                    }
                    WorkerMessage::Rpc {
                        id,
                        method,
                        payload,
                    } => {
                        if method == "crypto_random" {
                            let length = payload
                                .get("length")
                                .and_then(Json::as_u64)
                                .and_then(|length| usize::try_from(length).ok())
                                .filter(|length| *length <= MAX_CRYPTO_RANDOM_BYTES);
                            let result = if let Some(length) = length {
                                let mut bytes = vec![0; length];
                                rand::rng().fill_bytes(&mut bytes);
                                json!({"ok":true,"has_value":true,"value":bytes})
                            } else {
                                json!({"ok":false,"error":"Invalid crypto random byte request."})
                            };
                            if serde_json::to_writer(&mut stdin, &WorkerResponse { id, result })
                                .is_err()
                                || stdin.write_all(b"\n").is_err()
                                || stdin.flush().is_err()
                            {
                                let _ = child.kill();
                                let _ = child.wait();
                                return failure(
                                    "Unable to reply to the JavaScriptCore worker.",
                                    Vec::new(),
                                );
                            }
                        } else if method == "tool_execute" {
                            let task_host = host.clone();
                            let task_prepared = prepared.clone();
                            let task_cancelled = cancelled.clone();
                            let task_tx = completed_tx.clone();
                            host_tasks.push(handle.spawn(async move {
                                let result = execute_tool_rpc(
                                    payload,
                                    task_prepared,
                                    task_host,
                                    task_cancelled,
                                    deadline,
                                )
                                .await;
                                let _ = task_tx.send((id, result));
                            }));
                        } else {
                            let _ = child.kill();
                            let _ = child.wait();
                            return failure(
                                &format!("Unknown JavaScriptCore worker RPC method '{method}'."),
                                Vec::new(),
                            );
                        }
                    }
                    WorkerMessage::Result { result } => {
                        for task in host_tasks.drain(..) {
                            task.abort();
                        }
                        let status = child.wait();
                        if !matches!(status, Ok(status) if status.success()) {
                            return failure(
                                "JavaScriptCore worker exited unsuccessfully.",
                                Vec::new(),
                            );
                        }
                        return result;
                    }
                }
            }
            Ok(Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
                return failure(
                    &format!("Unable to read the JavaScriptCore worker result: {error}"),
                    Vec::new(),
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = child.kill();
                let _ = child.wait();
                for task in host_tasks.drain(..) {
                    task.abort();
                }
                return failure(
                    "JavaScriptCore worker stopped without a result.",
                    Vec::new(),
                );
            }
        }
    }
}

const DEFAULT_WORKER_CPU_LIMIT_SECONDS: u64 = 30;

fn worker_cpu_limit_seconds(limits: ResolvedLimits) -> u64 {
    limits
        .timeout_ms
        .map_or(DEFAULT_WORKER_CPU_LIMIT_SECONDS, |timeout_ms| {
            timeout_ms
                .saturating_add(999)
                .checked_div(1000)
                .unwrap_or(0)
                .saturating_add(2)
                .max(2)
        })
}

fn configure_worker_cpu_limit(command: &mut Command, soft_limit_seconds: u64) {
    use std::os::unix::process::CommandExt;

    let soft_limit = soft_limit_seconds as libc::rlim_t;
    let hard_limit = soft_limit.saturating_add(1);
    // Set the limit before sandbox-exec starts so the restriction is inherited by the worker.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: soft_limit,
                rlim_max: hard_limit,
            };
            if libc::setrlimit(libc::RLIMIT_CPU, &limit) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn worker_child_observes_cpu_time_limit() {
        let start = Instant::now();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "while :; do :; done"]);
        configure_worker_cpu_limit(&mut command, 1);
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn CPU-bound child");
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().expect("check CPU-bound child") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("CPU-bound child exceeded its operating-system CPU limit");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(status.signal(), Some(libc::SIGXCPU));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

pub fn run_stdio_worker() -> Result<(), String> {
    use std::io::stdin;

    let mut input = String::new();
    stdin()
        .lock()
        .take(8 * 1024 * 1024)
        .read_line(&mut input)
        .map_err(|error| format!("Unable to read worker request: {error}"))?;
    let request: WorkerRequest =
        serde_json::from_str(&input).map_err(|error| format!("Invalid worker request: {error}"))?;
    let prepared = Prepared::new(request.tools).map_err(|error| error.to_string())?;
    let host = Arc::new(crate::host::NoTools);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let _enter = runtime.enter();
    let limits = ResolvedLimits {
        timeout_ms: None,
        max_tool_calls: request.max_tool_calls,
        max_output_bytes: request.max_output_bytes,
    };
    let result = execute(
        &request.code,
        Arc::new(prepared),
        host,
        Arc::new(Vec::new()),
        Arc::new(request.bindings),
        limits,
        request.custom_globals,
        Arc::new(AtomicBool::new(false)),
    );
    serde_json::to_writer(std::io::stdout().lock(), &WorkerMessage::Result { result })
        .map_err(|error| format!("Unable to write worker result: {error}"))?;
    use std::io::Write as _;
    std::io::stdout()
        .lock()
        .write_all(b"\n")
        .map_err(|error| format!("Unable to finish worker response: {error}"))
}

fn failure(message: &str, tool_calls: Vec<ToolCall>) -> ExecResult {
    ExecResult::Failure {
        error: Diagnostic::new(DiagnosticKind::ExecutionFailure, message),
        logs: None,
        truncated: false,
        tool_calls,
    }
}

fn failure_with_logs(
    message: &str,
    tool_calls: Vec<ToolCall>,
    logs: &RefCell<Vec<String>>,
) -> ExecResult {
    let logs = logs.borrow();
    ExecResult::Failure {
        error: Diagnostic::new(DiagnosticKind::ExecutionFailure, message),
        logs: (!logs.is_empty()).then(|| logs.clone()),
        truncated: false,
        tool_calls,
    }
}

fn diagnostic_kind(kind: &str) -> Option<DiagnosticKind> {
    match kind {
        "InvalidToolInput" => Some(DiagnosticKind::InvalidToolInput),
        "InvalidToolOutput" => Some(DiagnosticKind::InvalidToolOutput),
        "ToolFailure" => Some(DiagnosticKind::ToolFailure),
        "UnknownTool" => Some(DiagnosticKind::UnknownTool),
        "TimeoutExceeded" => Some(DiagnosticKind::TimeoutExceeded),
        _ => None,
    }
}

fn failure_with_kind_and_logs(
    message: &str,
    kind: DiagnosticKind,
    tool_calls: Vec<ToolCall>,
    logs: &RefCell<Vec<String>>,
) -> ExecResult {
    let logs = logs.borrow();
    ExecResult::Failure {
        error: Diagnostic::new(kind, message),
        logs: (!logs.is_empty()).then(|| logs.clone()),
        truncated: false,
        tool_calls,
    }
}

//! The JavaScriptCore prototype backend: runs Code Mode programs in JSC, in process or in an isolated worker
//! subprocess, bridging tools and host values over JSON.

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

mod convert;
mod in_process;
mod natives;
mod runtime;
mod worker;

use convert::{host_to_js, host_to_json, js_to_host, json_to_js};
pub(crate) use in_process::execute;
use natives::{call_native, finalize_native, host_error_text};
use runtime::{JsString, Runtime, stringify_value, wrap_promise};
use worker::execute_isolated;
pub use worker::run_stdio_worker;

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

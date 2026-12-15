//! Running a program: the async and blocking entry points, the dedicated interpreter thread, and the JSC backend's
//! custom globals.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )
))]
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )
))]
use serde_json::Value as Json;

use super::output::bound_output;
#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )
))]
use super::validate_jsc_global_data;
use super::{CodeMode, ExecResult, ExecutionBackend, STACK_SIZE};
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::interp::set_rt;
#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )
))]
use crate::{
    data::to_boundary,
    interp::{Builtins, Interp, Interrupt, Site},
    tool_runtime::ToolRuntime,
};

impl CodeMode {
    /// Runs one program. The future is `Send`; the interpreter runs on a dedicated thread and host futures are
    /// polled there inside the caller's tokio runtime context. Dropping the future interrupts the execution.
    pub async fn execute(&self, code: &str) -> ExecResult {
        if code
            .trim_matches(|c: char| {
                (c as u32) < 0x10000 && crate::number::is_js_whitespace(c as u16)
            })
            .is_empty()
        {
            return ExecResult::Failure {
                error: Diagnostic::new(DiagnosticKind::ParseError, "Code cannot be empty."),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            };
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        let guard = CancelOnDrop(cancelled.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let this = self.clone();
        let code = code.to_string();
        let handle = tokio::runtime::Handle::try_current().ok();
        let spawned = std::thread::Builder::new()
            .name("codemode".into())
            .stack_size(STACK_SIZE)
            .spawn(move || {
                let _enter = handle.as_ref().map(|h| h.enter());
                let result = this.run_on_thread(&code, cancelled);
                let _ = tx.send(result);
            });
        if spawned.is_err() {
            return ExecResult::Failure {
                error: Diagnostic::new(
                    DiagnosticKind::ExecutionFailure,
                    "Unable to start the interpreter thread.",
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            };
        }
        let result = rx.await.unwrap_or_else(|_| ExecResult::Failure {
            error: Diagnostic::new(
                DiagnosticKind::ExecutionFailure,
                "The interpreter thread stopped unexpectedly.",
            ),
            logs: None,
            truncated: false,
            tool_calls: Vec::new(),
        });
        drop(guard);
        result
    }

    /// Runs a program synchronously on the current thread (blocking). Prefer [`CodeMode::execute`].
    pub fn execute_blocking(&self, code: &str) -> ExecResult {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(self.execute(code))
    }

    fn run_on_thread(&self, code: &str, cancelled: Arc<AtomicBool>) -> ExecResult {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match self.backend {
                ExecutionBackend::Rust => self.run_program(code, cancelled),
                #[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
                ExecutionBackend::JavaScriptCore => crate::jsc_backend::execute(
                    code,
                    self.prepared.clone(),
                    self.host.clone(),
                    self.run_extensions.clone(),
                    self.bindings.clone(),
                    self.limits,
                    match self.jsc_custom_globals() {
                        Ok(globals) => globals,
                        Err(error) => {
                            return ExecResult::Failure {
                                error: Diagnostic::new(DiagnosticKind::ExecutionFailure, error),
                                logs: None,
                                truncated: false,
                                tool_calls: Vec::new(),
                            };
                        }
                    },
                    cancelled,
                ),
                #[cfg(all(
                    feature = "bun-prototype",
                    any(target_os = "macos", target_os = "linux")
                ))]
                ExecutionBackend::BunCodeMode => crate::bun_backend::execute(
                    code,
                    self.prepared.clone(),
                    self.host.clone(),
                    self.run_extensions.clone(),
                    self.bindings.clone(),
                    self.limits,
                    match self.jsc_custom_globals() {
                        Ok(globals) => globals,
                        Err(error) => {
                            return ExecResult::Failure {
                                error: Diagnostic::new(DiagnosticKind::ExecutionFailure, error),
                                logs: None,
                                truncated: false,
                                tool_calls: Vec::new(),
                            };
                        }
                    },
                    cancelled,
                    &self.bun_worker_pool,
                    self.session_store.clone(),
                ),
            }));
        let result = result.unwrap_or_else(|_| ExecResult::Failure {
            error: Diagnostic::new(
                DiagnosticKind::ExecutionFailure,
                "The interpreter failed unexpectedly.",
            ),
            logs: None,
            truncated: false,
            tool_calls: Vec::new(),
        });
        // Break reference cycles so every object of this run is released.
        if let Some(rt) = crate::interp::current_rt() {
            rt.runner.teardown();
            rt.hosted.borrow_mut().clear();
        }
        set_rt(None);
        crate::interp::teardown_envs();
        crate::object::teardown_registry();
        match self.limits.max_output_bytes {
            Some(max) => bound_output(result, max),
            None => result,
        }
    }

    #[cfg(any(
        all(feature = "jsc-prototype", target_os = "macos"),
        all(
            feature = "bun-prototype",
            any(target_os = "macos", target_os = "linux")
        )
    ))]
    fn jsc_custom_globals(&self) -> Result<Vec<(String, Json)>, String> {
        let Some(factory) = &self.globals else {
            return Ok(Vec::new());
        };
        let rt = Rc::new(Interp {
            builtins: Builtins::new(),
            compatibility: self.compatibility,
            runner: Default::default(),
            tools: ToolRuntime::new(
                self.prepared.clone(),
                self.host.clone(),
                self.limits.max_tool_calls,
            ),
            logs: RefCell::new(Vec::new()),
            templates: RefCell::new(HashMap::new()),
            global: RefCell::new(None),
            interrupt: Interrupt {
                deadline: Cell::new(None),
                cancelled: Arc::new(AtomicBool::new(false)),
                counter: Cell::new(0),
                fired: Cell::new(false),
            },
            extensions: self.run_extensions.as_ref().clone(),
            var_names: RefCell::new(HashMap::new()),
            arguments_use: RefCell::new(HashMap::new()),
            modules: RefCell::new(HashMap::new()),
            namespaces: RefCell::new(HashMap::new()),
            hosted: RefCell::new(HashMap::new()),
            error_stacks: RefCell::new(vec![vec![crate::interp::ErrorFrame {
                name: "<program>".into(),
                callsite: None,
            }]]),
        });
        set_rt(Some(rt.clone()));
        let values = factory(&rt);
        let mut globals = Vec::with_capacity(values.len());
        for (name, value) in values {
            if let Err(reason) =
                validate_jsc_global_data(&value, &mut std::collections::HashSet::new())
            {
                rt.runner.teardown();
                rt.hosted.borrow_mut().clear();
                set_rt(None);
                crate::interp::teardown_envs();
                crate::object::teardown_registry();
                return Err(format!(
                    "JavaScriptCore worker custom global '{name}' is not JSON data: {reason}."
                ));
            }
            let value = match futures::executor::block_on(to_boundary(&rt, value, Site::default()))
            {
                Ok(Some(value)) => value,
                Ok(None) => Json::Null,
                Err(error) => {
                    rt.runner.teardown();
                    rt.hosted.borrow_mut().clear();
                    set_rt(None);
                    crate::interp::teardown_envs();
                    crate::object::teardown_registry();
                    return Err(format!(
                        "Unable to serialize custom global '{name}': {error:?}"
                    ));
                }
            };
            globals.push((name, value));
        }
        rt.runner.teardown();
        rt.hosted.borrow_mut().clear();
        set_rt(None);
        crate::interp::teardown_envs();
        crate::object::teardown_registry();
        Ok(globals)
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

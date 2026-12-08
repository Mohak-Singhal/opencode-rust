//! Public API: build a runtime over tools and run programs. Port of `codemode.ts` and `interpreter/execute.ts`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::data::{json_number, to_boundary};
use crate::host::{Extension, Host};
use crate::interp::errors::{Diagnostic, DiagnosticKind, Thrown};
use crate::interp::eval::Frame;
use crate::interp::globals::{GLOBAL_NAMES, globals, normalize_error};
use crate::interp::runner::Outcome;
use crate::interp::{Binding, Builtins, Interp, Interrupt, Site, new_env, set_rt};
use crate::tool_runtime::{Prepared, ToolDescription, ToolEntry, ToolRuntime};

/// Resource budgets enforced during each execution. No defaults: absent means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExecutionLimits {
    /// Wall-clock milliseconds before interruption (safe integer >= 1).
    pub timeout_ms: Option<f64>,
    /// Maximum number of admitted tool calls (safe integer >= 0).
    pub max_tool_calls: Option<f64>,
    /// Maximum UTF-8 bytes retained from the result and logs; warnings have a separate equal budget.
    pub max_output_bytes: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResolvedLimits {
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) max_tool_calls: Option<usize>,
    pub(crate) max_output_bytes: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecutionBackend {
    #[default]
    Rust,
    #[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
    JavaScriptCore,
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    BunCodeMode,
}

/// Errors constructing a runtime (upstream throws `RangeError`/`TypeError` from `CodeMode.make`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodeModeError {
    #[error("{0}")]
    Range(String),
    #[error("{0}")]
    Type(String),
}

fn validate(name: &str, value: Option<f64>, minimum: f64) -> Result<Option<f64>, CodeModeError> {
    if let Some(v) = value
        && (!(v.is_finite() && v.fract() == 0.0 && v.abs() <= 9007199254740991.0) || v < minimum)
    {
        return Err(CodeModeError::Range(format!(
            "{name} must be a safe integer greater than or equal to {minimum}."
        )));
    }
    Ok(value)
}

/// A tool call admitted during an execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
}

/// The structured success or diagnostic returned by an execution. Program failures are data.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExecResult {
    Success {
        value: Json,
        warnings: Option<Vec<Diagnostic>>,
        logs: Option<Vec<String>>,
        truncated: bool,
        tool_calls: Vec<ToolCall>,
    },
    Failure {
        error: Diagnostic,
        logs: Option<Vec<String>>,
        truncated: bool,
        tool_calls: Vec<ToolCall>,
    },
}

impl ExecResult {
    pub fn ok(&self) -> bool {
        matches!(self, ExecResult::Success { .. })
    }
    pub fn logs(&self) -> Option<&Vec<String>> {
        match self {
            ExecResult::Success { logs, .. } | ExecResult::Failure { logs, .. } => logs.as_ref(),
        }
    }
    pub fn tool_calls(&self) -> &[ToolCall] {
        match self {
            ExecResult::Success { tool_calls, .. } | ExecResult::Failure { tool_calls, .. } => {
                tool_calls
            }
        }
    }
    /// The upstream `CodeMode.Result` JSON shape, key order included.
    pub fn to_json(&self) -> Json {
        let mut map = Map::new();
        let calls = Json::Array(
            self.tool_calls()
                .iter()
                .map(|c| serde_json::json!({ "name": c.name }))
                .collect(),
        );
        match self {
            ExecResult::Success {
                value,
                warnings,
                logs,
                truncated,
                ..
            } => {
                map.insert("ok".into(), Json::Bool(true));
                map.insert("value".into(), value.clone());
                if let Some(w) = warnings {
                    map.insert("warnings".into(), serde_json::to_value(w).unwrap());
                }
                if let Some(l) = logs {
                    map.insert("logs".into(), serde_json::to_value(l).unwrap());
                }
                if *truncated {
                    map.insert("truncated".into(), Json::Bool(true));
                }
            }
            ExecResult::Failure {
                error,
                logs,
                truncated,
                ..
            } => {
                map.insert("ok".into(), Json::Bool(false));
                map.insert("error".into(), serde_json::to_value(error).unwrap());
                if let Some(l) = logs {
                    map.insert("logs".into(), serde_json::to_value(l).unwrap());
                }
                if *truncated {
                    map.insert("truncated".into(), Json::Bool(true));
                }
            }
        }
        map.insert("toolCalls".into(), calls);
        Json::Object(map)
    }
}

/// Extra program globals built inside the interpreter thread (test harnesses only).
#[doc(hidden)]
pub type GlobalsFactory =
    Arc<dyn Fn(&crate::interp::Rt) -> Vec<(String, crate::value::Value)> + Send + Sync>;

/// Options for one run (upstream `RunOptions`).
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Which of the runtime's extensions the run gets as globals; all of them when `None`. See
    /// [`CodeMode::select_extensions`].
    pub extensions: Option<Vec<Arc<dyn Extension>>>,
}

/// Per-runtime JavaScript behavior contract. The pinned profile preserves quirks observed in
/// OpenCode v2.4.2's exact Psychoscript runtime; Modern keeps the later Rust semantics.
/// Neither profile is a claim of exhaustive ECMAScript conformance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompatibilityProfile {
    /// The Rust development baseline's newer semantics for subclassing, iterator validation and WebIDL.
    #[default]
    Modern,
    /// Reproduce confirmed observable OpenCode v2.4.2 behavior in those three areas.
    OpenCodeV242,
}

/// A reusable confined runtime over explicit tools.
#[derive(Clone)]
pub struct CodeMode {
    prepared: Arc<Prepared>,
    host: Arc<dyn Host>,
    /// Every extension the runtime was made with.
    extensions: Arc<Vec<Arc<dyn Extension>>>,
    /// The ones its runs get (see `select_extensions`).
    run_extensions: Arc<Vec<Arc<dyn Extension>>>,
    limits: ResolvedLimits,
    globals: Option<GlobalsFactory>,
    /// Read-only JSON values bound in the program's outer global scope (upstream `execute(code, bindings)`).
    bindings: Arc<Vec<(String, Json)>>,
    compatibility: CompatibilityProfile,
    backend: ExecutionBackend,
    /// Blob store for Bun-session binding spill (leaf-1.2.3); memory-backed
    /// unless [`CodeMode::with_session_store`] installs a tracked/SQLite one.
    session_store: Arc<dyn crate::repl::SessionStore>,
    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    bun_worker_pool: Arc<std::sync::Mutex<Option<crate::bun_backend::PooledWorker>>>,
}

#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(feature = "bun-prototype", target_os = "macos")
))]
fn validate_jsc_global_data(
    value: &crate::value::Value,
    seen: &mut std::collections::HashSet<usize>,
) -> Result<(), String> {
    use crate::object::{ObjKind, entries};
    use crate::value::Value;

    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(()),
        Value::Object(object) => {
            if !seen.insert(object.addr()) {
                return Err("cyclic object".into());
            }
            let result = match object.kind() {
                ObjKind::Array(array) => {
                    for item in &array.borrow().items {
                        let Some(item) = item else {
                            return Err("sparse arrays".into());
                        };
                        validate_jsc_global_data(item, seen)?;
                    }
                    Ok(())
                }
                ObjKind::Ordinary => {
                    for (_, item) in entries(object).map_err(|_| "throwing property")? {
                        validate_jsc_global_data(&item, seen)?;
                    }
                    Ok(())
                }
                ObjKind::Function(_) => Err("functions".into()),
                ObjKind::Promise(_) => Err("Promises".into()),
                _ => Err("non-plain objects".into()),
            };
            seen.remove(&object.addr());
            result
        }
        Value::Undefined => Err("undefined values".into()),
        Value::BigInt(_) => Err("bigint values".into()),
        Value::Symbol(_) => Err("symbols".into()),
        Value::Tool(_) => Err("tool references".into()),
    }
}

/// Interpreter threads get a large stack: evaluation recursion is deep (call depth limit 10 000).
const STACK_SIZE: usize = 1 << 30;

impl CodeMode {
    /// Creates a runtime (upstream `CodeMode.make`).
    pub fn new(
        tools: Vec<ToolEntry>,
        host: Arc<dyn Host>,
        extensions: Vec<Arc<dyn Extension>>,
        limits: ExecutionLimits,
    ) -> Result<CodeMode, CodeModeError> {
        let prepared = Prepared::new(tools).map_err(CodeModeError::Type)?;
        let resolved = ResolvedLimits {
            timeout_ms: validate("timeoutMs", limits.timeout_ms, 1.0)?.map(|v| v as u64),
            max_tool_calls: validate("maxToolCalls", limits.max_tool_calls, 0.0)?
                .map(|v| v as usize),
            max_output_bytes: validate("maxOutputBytes", limits.max_output_bytes, 0.0)?
                .map(|v| v as usize),
        };
        let mut bound: Vec<String> = GLOBAL_NAMES.iter().map(|s| s.to_string()).collect();
        for extension in &extensions {
            for (name, value) in extension.values() {
                if !crate::interp::extensions::is_global_value(&value) {
                    return Err(CodeModeError::Type(format!(
                        "Extension \"{}\" global \"{name}\" must be a function or an object.",
                        extension.name()
                    )));
                }
                if bound.contains(&name) {
                    return Err(CodeModeError::Type(format!(
                        "Extension \"{}\" global \"{name}\" is already defined.",
                        extension.name()
                    )));
                }
                bound.push(name);
            }
        }
        let extensions = Arc::new(extensions);
        Ok(CodeMode {
            prepared: Arc::new(prepared),
            host,
            run_extensions: extensions.clone(),
            extensions,
            limits: resolved,
            globals: None,
            bindings: Arc::new(Vec::new()),
            compatibility: CompatibilityProfile::default(),
            backend: ExecutionBackend::Rust,
            session_store: Arc::new(crate::repl::MemorySessionStore::new()),
            #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
            bun_worker_pool: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    /// The execution backend this runtime runs on (REPL persistence is Rust-only).
    pub(crate) fn prepared_clone(&self) -> Arc<Prepared> {
        self.prepared.clone()
    }

    pub(crate) fn host_clone(&self) -> Arc<dyn Host> {
        self.host.clone()
    }

    pub(crate) fn extensions_clone(&self) -> Arc<Vec<Arc<dyn Extension>>> {
        self.run_extensions.clone()
    }

    pub(crate) fn bindings_clone(&self) -> Arc<Vec<(String, Json)>> {
        self.bindings.clone()
    }

    pub(crate) fn limits_clone(&self) -> ResolvedLimits {
        self.limits
    }

    #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
    pub(crate) fn bun_pool_clone(
        &self,
    ) -> Arc<std::sync::Mutex<Option<crate::bun_backend::PooledWorker>>> {
        self.bun_worker_pool.clone()
    }

    pub(crate) fn session_store_clone(&self) -> Arc<dyn crate::repl::SessionStore> {
        self.session_store.clone()
    }

    /// Interprets a Bun worker outcome JSON as an ExecResult (shared by the
    /// Bun session handle; mirrors `bun_backend::decode_result` field mapping).
    pub(crate) fn from_json_value_for_repl(value: &Json) -> ExecResult {
        let logs = value.get("logs").and_then(Json::as_array).map(|items| {
            items.iter().filter_map(Json::as_str).map(str::to_owned).collect()
        });
        let truncated = value
            .get("truncated")
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let tool_calls: Vec<ToolCall> = value
            .get("toolCalls")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        if value.get("ok") == Some(&Json::Bool(true)) {
            ExecResult::Success {
                value: value.get("value").cloned().unwrap_or(Json::Null),
                warnings: value
                    .get("warnings")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok()),
                logs,
                truncated,
                tool_calls,
            }
        } else {
            let error = value
                .get("error")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_else(|| {
                    Diagnostic::new(
                        DiagnosticKind::ExecutionFailure,
                        "Bun Code Mode returned an invalid failure.",
                    )
                });
            ExecResult::Failure {
                error,
                logs,
                truncated,
                tool_calls,
            }
        }
    }

    pub fn backend(&self) -> ExecutionBackend {
        self.backend
    }

    /// Installs the blob store used by Bun REPL sessions (spill/restore).
    pub fn with_session_store(mut self, store: Arc<dyn crate::repl::SessionStore>) -> CodeMode {
        self.session_store = store;
        self
    }

    
    pub fn with_execution_backend(mut self, backend: ExecutionBackend) -> CodeMode {
        self.backend = backend;
        self
    }

    /// The same runtime with only some of its extensions as globals in its runs (upstream 2.3.1 `RunOptions.extensions`,
    /// #64482); all of them by default. Each must be one the runtime was made with (the same `Arc`), else
    /// `Extension "<name>" isn't one this runtime was made with.` They keep the runtime's order, whatever order they
    /// are given in. Tools, limits and bindings are shared.
    pub fn select_extensions(
        &self,
        selected: &[Arc<dyn Extension>],
    ) -> Result<CodeMode, CodeModeError> {
        for extension in selected {
            if !self
                .extensions
                .iter()
                .any(|known| Arc::ptr_eq(known, extension))
            {
                return Err(CodeModeError::Type(format!(
                    "Extension \"{}\" isn't one this runtime was made with.",
                    extension.name()
                )));
            }
        }
        let picked = self
            .extensions
            .iter()
            .filter(|known| selected.iter().any(|e| Arc::ptr_eq(known, e)))
            .cloned();
        Ok(CodeMode {
            run_extensions: Arc::new(picked.collect()),
            ..self.clone()
        })
    }

    /// As [`CodeMode::select_extensions`], naming the extensions (each name must be one of the runtime's).
    pub fn select_extensions_named(&self, names: &[&str]) -> Result<CodeMode, CodeModeError> {
        if let Some(missing) = names
            .iter()
            .find(|name| !self.extensions.iter().any(|e| e.name() == **name))
        {
            return Err(CodeModeError::Type(format!(
                "Extension \"{missing}\" isn't one this runtime was made with."
            )));
        }
        let picked = self
            .extensions
            .iter()
            .filter(|e| names.contains(&e.name()))
            .cloned();
        Ok(CodeMode {
            run_extensions: Arc::new(picked.collect()),
            ..self.clone()
        })
    }

    /// Runs one program with options for this run (upstream `Runtime.execute(code, bindings, options)`): the same as
    /// `select_extensions(..)?.execute(code)`.
    pub async fn execute_with(
        &self,
        code: &str,
        options: &RunOptions,
    ) -> Result<ExecResult, CodeModeError> {
        let runtime = match &options.extensions {
            Some(selected) => self.select_extensions(selected)?,
            None => self.clone(),
        };
        Ok(runtime.execute(code).await)
    }

    /// Adds host-defined program globals (like upstream `executeProgram`'s `globals`); used by test harnesses.
    #[doc(hidden)]
    pub fn with_program_globals(mut self, factory: GlobalsFactory) -> CodeMode {
        self.globals = Some(factory);
        self
    }

    /// Binds read-only JSON values in the program's outer global scope, shadowable by top-level declarations
    /// (upstream `Runtime.execute(code, bindings)`).
    pub fn with_bindings(mut self, bindings: Vec<(String, Json)>) -> CodeMode {
        self.bindings = Arc::new(bindings);
        self
    }

    /// Select the observable JavaScript compatibility contract for this runtime.
    /// Application CodeMode execution selects OpenCodeV242; tests for newer JavaScript semantics
    /// may continue using Modern without affecting historical upstream replay fixtures.
    pub fn with_compatibility_profile(mut self, compatibility: CompatibilityProfile) -> CodeMode {
        self.compatibility = compatibility;
        self
    }

    /// Structured tool descriptions (path, description, generated signature), sorted by path.
    pub fn catalog(&self) -> Vec<ToolDescription> {
        self.prepared.catalog()
    }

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
                #[cfg(all(feature = "bun-prototype", target_os = "macos"))]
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
        all(feature = "bun-prototype", target_os = "macos")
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


    /// REPL session support (leaf-1.2.2): builds a fresh interpreter + global scope
    /// on the current thread, without running anything. The caller (a dedicated actor
    /// thread in `crate::repl`) owns the returned pair across cells; `Rc` state is
    /// thread-affine (thread-local `CURRENT`/`ENVS`/object registry), so a session
    /// must never migrate threads. Mirrors the one-shot setup in `run_program`.
    pub(crate) fn repl_create(
        &self,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(crate::interp::Rt, crate::interp::Env), ExecResult> {
        let deadline = self
            .limits
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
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
                deadline: Cell::new(deadline),
                cancelled,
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
        // Program code has no receiver: top-level `this` is undefined, as in a module.
        let global = new_env(None);
        global.set_binding(
            Rc::from("this"),
            Binding {
                mutable: false,
                value: crate::value::Value::Undefined,
                initialized: true,
            },
        );
        for (name, value) in globals(&rt) {
            global.set_binding(
                Rc::from(name),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        for (name, value) in self.bindings.iter() {
            let value = crate::data::from_json_value(&rt, value);
            global.set_binding(
                Rc::from(name.as_str()),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        let extension_globals = match crate::interp::extensions::extension_globals(&rt) {
            Ok(values) => values,
            Err(e) => {
                return Err(ExecResult::Failure {
                    error: normalize_error(&e),
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                });
            }
        };
        for (name, value) in extension_globals {
            global.set_binding(
                Rc::from(name.as_str()),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        if let Some(factory) = &self.globals {
            for (name, value) in factory(&rt) {
                global.set_binding(
                    Rc::from(name.as_str()),
                    Binding {
                        mutable: false,
                        value,
                        initialized: true,
                    },
                );
            }
        }
        *rt.global.borrow_mut() = Some(global.clone());
        Ok((rt, global))
    }

    /// Runs one REPL cell on a session created by [`CodeMode::repl_create`]: top-level
    /// declarations land in the persistent global scope. The session's cancellation
    /// flag lives in `rt.interrupt.cancelled` (reset by the actor before each cell).
    /// Logs and tool-call rows are cleared per cell; runner queues reset afterwards
    /// (`Runner::reset_between_cells`) so the next cell starts clean while program
    /// values survive.
    pub(crate) fn repl_cell(
        &self,
        rt: &crate::interp::Rt,
        global: &crate::interp::Env,
        code: &str,
    ) -> ExecResult {
        rt.interrupt.deadline.set(
            self.limits
                .timeout_ms
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
        );
        rt.interrupt.counter.set(0);
        rt.interrupt.fired.set(false);
        rt.logs.borrow_mut().clear();
        rt.tools.calls.borrow_mut().clear();
        let logs = |rt: &crate::interp::Rt| {
            let l = rt.logs.borrow();
            if l.is_empty() { None } else { Some(l.clone()) }
        };
        let calls = |rt: &crate::interp::Rt| {
            rt.tools
                .calls
                .borrow()
                .iter()
                .map(|n| ToolCall { name: n.clone() })
                .collect::<Vec<_>>()
        };
        let program = match parse_program(code) {
            Ok(p) => Rc::new(p),
            Err(error) => {
                return ExecResult::Failure {
                    error,
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                };
            }
        };
        let rt2 = rt.clone();
        let global2 = global.clone();
        let returned: Rc<RefCell<Option<Json>>> = Rc::new(RefCell::new(None));
        let slot = returned.clone();
        let main = Box::pin(async move {
            let frame = Frame::new(rt2.clone(), 0, Site::default());
            let value = frame.run_repl(&global2, &program).await?;
            let json = to_boundary(&rt2, value, Site::default()).await?;
            *slot.borrow_mut() = Some(json.unwrap_or(Json::Null));
            Ok(crate::value::Value::Undefined)
        });
        let outcome = rt.runner.run(rt, main);
        let timeout_failure = |rt: &crate::interp::Rt| ExecResult::Failure {
            error: Diagnostic::new(
                DiagnosticKind::TimeoutExceeded,
                format!(
                    "Execution timed out after {}ms.",
                    self.limits.timeout_ms.unwrap_or(0)
                ),
            ),
            logs: logs(rt),
            truncated: false,
            tool_calls: calls(rt),
        };
        let result = match outcome {
            Outcome::Stopped | Outcome::Done(Err(Thrown::Interrupt)) => timeout_failure(rt),
            Outcome::Done(Ok(_)) => {
                let value = returned.borrow_mut().take().unwrap_or(Json::Null);
                let warnings = rt.runner.diagnostics();
                ExecResult::Success {
                    value: normalize_numbers(value),
                    warnings: if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings)
                    },
                    logs: logs(rt),
                    truncated: false,
                    tool_calls: calls(rt),
                }
            }
            Outcome::Done(Err(e)) => ExecResult::Failure {
                error: normalize_error(&e),
                logs: logs(rt),
                truncated: false,
                tool_calls: calls(rt),
            },
        };
        rt.runner.reset_between_cells();
        result
    }

    /// Evaluates a program in `env` and returns its internal completion value (not the
    /// JSON boundary form). Used by REPL snapshot restore to materialize closures from
    /// their printed source in the captured (being-restored) scope.
    pub(crate) fn repl_eval_value(
        &self,
        rt: &crate::interp::Rt,
        env: &crate::interp::Env,
        code: &str,
    ) -> Result<crate::value::Value, String> {
        let program = parse_program(code).map_err(|e| e.message.clone())?;
        let program = Rc::new(program);
        let rt2 = rt.clone();
        let env2 = env.clone();
        let slot: Rc<RefCell<Option<crate::value::Value>>> = Rc::new(RefCell::new(None));
        let slot2 = slot.clone();
        let main = Box::pin(async move {
            let frame = Frame::new(rt2.clone(), 0, Site::default());
            let value = frame.run(&env2, &program).await?;
            *slot2.borrow_mut() = Some(value);
            Ok(crate::value::Value::Undefined)
        });
        let outcome = rt.runner.run(rt, main);
        let result = match outcome {
            Outcome::Done(Ok(_)) => Ok(slot.borrow_mut().take().unwrap_or_default()),
            Outcome::Done(Err(e)) => Err(normalize_error(&e).message),
            Outcome::Stopped => Err("interrupted".to_string()),
        };
        rt.runner.reset_between_cells();
        rt.interrupt.fired.set(false);
        result
    }

    fn run_program(&self, code: &str, cancelled: Arc<AtomicBool>) -> ExecResult {
        let deadline = self
            .limits
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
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
                deadline: Cell::new(deadline),
                cancelled: cancelled.clone(),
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
        let logs = |rt: &Rc<Interp>| {
            let l = rt.logs.borrow();
            if l.is_empty() { None } else { Some(l.clone()) }
        };
        let calls = |rt: &Rc<Interp>| {
            rt.tools
                .calls
                .borrow()
                .iter()
                .map(|n| ToolCall { name: n.clone() })
                .collect::<Vec<_>>()
        };

        let program = match parse_program(code) {
            Ok(p) => Rc::new(p),
            Err(error) => {
                return ExecResult::Failure {
                    error,
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                };
            }
        };
        // Program code has no receiver: top-level `this` is undefined, as in a module.
        let global = new_env(None);
        global.set_binding(
            Rc::from("this"),
            Binding {
                mutable: false,
                value: crate::value::Value::Undefined,
                initialized: true,
            },
        );
        for (name, value) in globals(&rt) {
            global.set_binding(
                Rc::from(name),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        for (name, value) in self.bindings.iter() {
            let value = crate::data::from_json_value(&rt, value);
            global.set_binding(
                Rc::from(name.as_str()),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        let extension_globals = match crate::interp::extensions::extension_globals(&rt) {
            Ok(values) => values,
            Err(e) => {
                return ExecResult::Failure {
                    error: normalize_error(&e),
                    logs: None,
                    truncated: false,
                    tool_calls: Vec::new(),
                };
            }
        };
        for (name, value) in extension_globals {
            global.set_binding(
                Rc::from(name.as_str()),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        if let Some(factory) = &self.globals {
            for (name, value) in factory(&rt) {
                global.set_binding(
                    Rc::from(name.as_str()),
                    Binding {
                        mutable: false,
                        value,
                        initialized: true,
                    },
                );
            }
        }
        *rt.global.borrow_mut() = Some(global.clone());

        let rt2 = rt.clone();
        let returned: Rc<RefCell<Option<Json>>> = Rc::new(RefCell::new(None));
        let slot = returned.clone();
        // The program's body, as the first job: its completion value, copied out for the host.
        let main = Box::pin(async move {
            let frame = Frame::new(rt2.clone(), 0, Site::default());
            let value = frame.run(&global, &program).await?;
            let json = to_boundary(&rt2, value, Site::default()).await?;
            *slot.borrow_mut() = Some(json.unwrap_or(Json::Null));
            Ok(crate::value::Value::Undefined)
        });
        let outcome = rt.runner.run(&rt, main);
        let timeout_failure = |rt: &Rc<Interp>| ExecResult::Failure {
            error: Diagnostic::new(
                DiagnosticKind::TimeoutExceeded,
                format!(
                    "Execution timed out after {}ms.",
                    self.limits.timeout_ms.unwrap_or(0)
                ),
            ),
            logs: logs(rt),
            truncated: false,
            tool_calls: calls(rt),
        };
        match outcome {
            Outcome::Stopped | Outcome::Done(Err(Thrown::Interrupt)) => {
                rt.runner.interrupt();
                timeout_failure(&rt)
            }
            Outcome::Done(Ok(_)) => {
                let value = returned.borrow_mut().take().unwrap_or(Json::Null);
                // Host work the program left running is interrupted, not awaited.
                rt.runner.interrupt();
                let warnings = rt.runner.diagnostics();
                ExecResult::Success {
                    value: normalize_numbers(value),
                    warnings: if warnings.is_empty() {
                        None
                    } else {
                        Some(warnings)
                    },
                    logs: logs(&rt),
                    truncated: false,
                    tool_calls: calls(&rt),
                }
            }
            Outcome::Done(Err(e)) => {
                let error = normalize_error(&e);
                rt.runner.interrupt();
                ExecResult::Failure {
                    error,
                    logs: logs(&rt),
                    truncated: false,
                    tool_calls: calls(&rt),
                }
            }
        }
    }
}

/// `parseProgram`: acorn with `allowImportExportEverywhere` (imports bind globals by module name; scripts keep
/// sloppy-mode semantics), and a top-level export is a located `ParseError`.
pub(crate) fn parse_program(code: &str) -> Result<crate::ast::Program, Diagnostic> {
    let program = crate::parser::parse(code).map_err(|e| parse_diagnostic(&e))?;
    if let Some(exported) = program
        .body
        .iter()
        .find(|s| matches!(s, crate::ast::Stmt::Export(_)))
    {
        let loc = exported.loc();
        let location = crate::interp::errors::Location {
            line: loc.line,
            column: loc.column + 1,
        };
        return Err(Diagnostic {
            kind: DiagnosticKind::ParseError,
            message: format!(
                "SyntaxError: Exports aren't available. Return the result instead. (line {}, col {})",
                location.line, location.column
            ),
            location: Some(location),
            suggestions: None,
        });
    }
    Ok(program)
}

/// A located `ParseError` for acorn's syntax errors (`parseDiagnostic`). Nesting too deep for the parser is the
/// host-stack overflow upstream hits instead, which normalizes to the nesting-depth failure.
pub(crate) fn parse_diagnostic(error: &crate::parser::ParseError) -> Diagnostic {
    if error.depth {
        return Diagnostic::new(
            DiagnosticKind::ExecutionFailure,
            "Execution exceeded the maximum nesting depth.",
        );
    }
    let location = crate::interp::errors::Location {
        line: error.line,
        column: error.column + 1,
    };
    // Acorn appends ` (line:column)` to its messages.
    let reason = match error.message.rfind(" (") {
        Some(i)
            if error.message.ends_with(')')
                && error.message[i + 2..error.message.len() - 1]
                    .split_once(':')
                    .map(|(l, c)| {
                        !l.is_empty()
                            && !c.is_empty()
                            && l.bytes().all(|b| b.is_ascii_digit())
                            && c.bytes().all(|b| b.is_ascii_digit())
                    })
                    .unwrap_or(false) =>
        {
            &error.message[..i]
        }
        _ => error.message.as_str(),
    };
    let sentence = if reason.ends_with('.') {
        reason.to_string()
    } else {
        format!("{reason}.")
    };
    let text = format!("{sentence} Code must be plain JavaScript written as a program body.");
    Diagnostic {
        kind: DiagnosticKind::ParseError,
        message: format!(
            "SyntaxError: {text} (line {}, col {})",
            location.line, location.column
        ),
        location: Some(location),
        suggestions: None,
    }
}

fn normalize_numbers(value: Json) -> Json {
    match value {
        Json::Number(n) => json_number(n.as_f64().unwrap_or(0.0)),
        Json::Array(a) => Json::Array(a.into_iter().map(normalize_numbers).collect()),
        Json::Object(m) => Json::Object(
            m.into_iter()
                .map(|(k, v)| (k, normalize_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn utf8_truncate(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

// Warnings have a separate budget so result data cannot starve diagnostics.
pub(crate) fn bound_output(result: ExecResult, max: usize) -> ExecResult {
    let mut truncated = false;
    let mut value = Json::Null;
    let mut value_bytes = 0;
    let (warnings, logs) = match &result {
        ExecResult::Success {
            value: v,
            warnings,
            logs,
            ..
        } => {
            let serialized = crate::data::stringify(v, "");
            let bytes = serialized.len();
            if bytes > max {
                truncated = true;
                value = Json::String(format!(
                    "{} [result truncated: {bytes} bytes exceeds the {max}-byte output limit; return a smaller value]",
                    utf8_truncate(&serialized, max)
                ));
                value_bytes = max;
            } else {
                value = v.clone();
                value_bytes = bytes;
            }
            (
                warnings.clone().unwrap_or_default(),
                logs.clone().unwrap_or_default(),
            )
        }
        ExecResult::Failure { logs, .. } => (Vec::new(), logs.clone().unwrap_or_default()),
    };
    let mut kept_warnings = Vec::new();
    let mut warning_bytes = 0;
    for w in &warnings {
        let bytes = serde_json::to_string(w).unwrap().len() + 1;
        if warning_bytes + bytes > max {
            break;
        }
        warning_bytes += bytes;
        kept_warnings.push(w.clone());
    }
    if kept_warnings.len() < warnings.len() {
        truncated = true;
        kept_warnings.push(Diagnostic::new(
            DiagnosticKind::Truncated,
            format!(
                "{} additional warnings omitted by the output limit.",
                warnings.len() - kept_warnings.len()
            ),
        ));
    }
    let mut kept = Vec::new();
    let budget = max.saturating_sub(value_bytes);
    let mut log_bytes = 0;
    for line in &logs {
        let bytes = line.len() + 1;
        if log_bytes + bytes > budget {
            break;
        }
        log_bytes += bytes;
        kept.push(line.clone());
    }
    if kept.len() < logs.len() {
        truncated = true;
        kept.push(format!(
            "[logs truncated: showing {} of {} lines]",
            kept.len(),
            logs.len()
        ));
    }
    if !truncated {
        return result;
    }
    let logs_part = if kept.is_empty() { None } else { Some(kept) };
    match result {
        ExecResult::Success { tool_calls, .. } => ExecResult::Success {
            value,
            warnings: if kept_warnings.is_empty() {
                None
            } else {
                Some(kept_warnings)
            },
            logs: logs_part,
            truncated: true,
            tool_calls,
        },
        ExecResult::Failure {
            error, tool_calls, ..
        } => ExecResult::Failure {
            error,
            logs: logs_part,
            truncated: true,
            tool_calls,
        },
    }
}

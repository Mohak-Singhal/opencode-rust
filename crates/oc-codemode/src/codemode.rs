//! Public API: build a runtime over tools and run programs. Port of `codemode.ts` and `interpreter/execute.ts`.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::host::{Extension, Host};
use crate::interp::errors::Diagnostic;
use crate::interp::globals::GLOBAL_NAMES;
use crate::tool_runtime::{Prepared, ToolDescription, ToolEntry};

mod execution;
mod output;
mod parse;
mod program;
mod repl_entry;

#[cfg(all(feature = "jsc-prototype", target_os = "macos"))]
pub(crate) use output::bound_output;
pub(crate) use parse::parse_program;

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
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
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
                    map.insert(
                        "warnings".into(),
                        serde_json::to_value(w).expect("plain data types serialize to JSON"),
                    );
                }
                if let Some(l) = logs {
                    map.insert(
                        "logs".into(),
                        serde_json::to_value(l).expect("plain data types serialize to JSON"),
                    );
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
                map.insert(
                    "error".into(),
                    serde_json::to_value(error).expect("plain data types serialize to JSON"),
                );
                if let Some(l) = logs {
                    map.insert(
                        "logs".into(),
                        serde_json::to_value(l).expect("plain data types serialize to JSON"),
                    );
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
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    bun_worker_pool: Arc<std::sync::Mutex<Option<crate::bun_backend::PooledWorker>>>,
}

#[cfg(any(
    all(feature = "jsc-prototype", target_os = "macos"),
    all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    )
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
            #[cfg(all(
                feature = "bun-prototype",
                any(target_os = "macos", target_os = "linux")
            ))]
            bun_worker_pool: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    /// The execution backend this runtime runs on (REPL persistence is Rust-only).
    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn prepared_clone(&self) -> Arc<Prepared> {
        self.prepared.clone()
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn host_clone(&self) -> Arc<dyn Host> {
        self.host.clone()
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn extensions_clone(&self) -> Arc<Vec<Arc<dyn Extension>>> {
        self.run_extensions.clone()
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn bindings_clone(&self) -> Arc<Vec<(String, Json)>> {
        self.bindings.clone()
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn limits_clone(&self) -> ResolvedLimits {
        self.limits
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn bun_pool_clone(
        &self,
    ) -> Arc<std::sync::Mutex<Option<crate::bun_backend::PooledWorker>>> {
        self.bun_worker_pool.clone()
    }

    #[cfg(all(
        feature = "bun-prototype",
        any(target_os = "macos", target_os = "linux")
    ))]
    pub(crate) fn session_store_clone(&self) -> Arc<dyn crate::repl::SessionStore> {
        self.session_store.clone()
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
}

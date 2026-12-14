//! The REPL entry points on [`CodeMode`]: creating a session, running a cell, and evaluating a value in it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::Value as Json;

use super::output::normalize_numbers;
use super::parse::parse_program;
use super::{CodeMode, ExecResult, ToolCall};
use crate::data::to_boundary;
use crate::interp::errors::{Diagnostic, DiagnosticKind, Thrown};
use crate::interp::eval::Frame;
use crate::interp::globals::{globals, normalize_error};
use crate::interp::runner::Outcome;
use crate::interp::{Binding, Builtins, Interp, Interrupt, Site, new_env, set_rt};
use crate::tool_runtime::ToolRuntime;

impl CodeMode {
    /// REPL session support (leaf-1.2.2): builds a fresh interpreter + global scope
    /// on the current thread, without running anything. The caller (a dedicated actor
    /// thread in `crate::repl`) owns the returned pair across cells; `Rc` state is
    /// thread-affine (thread-local `CURRENT`/`ENVS`/object registry), so a session
    /// must never migrate threads. Mirrors the one-shot setup in `run_program`.
    // `ExecResult` is the crate's public outcome type; boxing its failure payload would ripple every construction.
    #[allow(clippy::result_large_err)]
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
}

//! One interpreter run of a program: globals, tool bindings, limits, and the final [`ExecResult`].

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
use crate::interp::{Binding, Builtins, Env, Interp, Interrupt, Site, new_env, set_rt};
use crate::tool_runtime::ToolRuntime;

impl CodeMode {
    fn new_interp(&self, deadline: Option<Instant>, cancelled: &Arc<AtomicBool>) -> Rc<Interp> {
        Rc::new(Interp {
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
        })
    }

    /// Bind `this`, the standard globals, host bindings, extension globals and custom globals.
    // reason: the error is the run's final `ExecResult`, returned to the caller unchanged; boxing it would add an
    // allocation on every failed run for no benefit.
    #[allow(clippy::result_large_err)]
    fn install_globals(&self, rt: &Rc<Interp>, global: &Env) -> Result<(), ExecResult> {
        // Program code has no receiver: top-level `this` is undefined, as in a module.
        global.set_binding(
            Rc::from("this"),
            Binding {
                mutable: false,
                value: crate::value::Value::Undefined,
                initialized: true,
            },
        );
        for (name, value) in globals(rt) {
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
            let value = crate::data::from_json_value(rt, value);
            global.set_binding(
                Rc::from(name.as_str()),
                Binding {
                    mutable: false,
                    value,
                    initialized: true,
                },
            );
        }
        let extension_globals = match crate::interp::extensions::extension_globals(rt) {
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
            for (name, value) in factory(rt) {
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
        Ok(())
    }

    pub(super) fn run_program(&self, code: &str, cancelled: Arc<AtomicBool>) -> ExecResult {
        let deadline = self
            .limits
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        let rt = self.new_interp(deadline, &cancelled);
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
        if let Err(result) = self.install_globals(&rt, &global) {
            return result;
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

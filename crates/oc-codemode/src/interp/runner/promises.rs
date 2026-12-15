//! Promise settlement and the main run loop (split from `runner` for
//! size; a second `impl Runner` block in a child module).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use futures::future::LocalBoxFuture;

use super::super::Rt;
use super::super::errors::{
    Diagnostic, DiagnosticKind, ErrorType, JsResult, PendingThrow, Thrown, locate, type_error,
};
use super::super::globals::normalize_error;
use crate::ast::Loc;
use crate::object::{Obj, get};
use crate::value::{PropKey, Value};

use super::{Exit, Outcome, PState, Parked, Reaction, Runner, TaskId, promise_state, suspend};

impl Runner {
    /// PromiseResolve(%Promise%, value).
    pub fn promise_resolve(&self, rt: &Rt, value: Value) -> JsResult<Obj> {
        if let Value::Object(o) = &value
            && o.is_promise()
        {
            return Ok(o.clone());
        }
        let promise = self.new_promise(rt)?;
        self.resolve_with(rt, &promise, value, None);
        Ok(promise)
    }

    pub fn settle(&self, rt: &Rt, promise: &Obj, completion: Exit) {
        // A rejected value may be expensive to render for unhandled-rejection
        // diagnostics (e.g. a 10,000-element array). Check the actual deadline
        // before that work: a timed-out program must stop promptly instead of
        // spending seconds formatting warnings it will never return.
        if rt
            .interrupt
            .deadline
            .get()
            .is_some_and(|d| Instant::now() >= d)
            || rt.interrupt.cancelled.load(Ordering::Relaxed)
        {
            rt.interrupt.fired.set(true);
            return;
        }
        let Some(p) = promise_state(promise) else {
            return;
        };
        if p.state.get() != PState::Pending {
            return;
        }
        self.pending.set(self.pending.get().saturating_sub(1));
        p.state.set(if completion.is_ok() {
            PState::Fulfilled
        } else {
            PState::Rejected
        });
        *p.result.borrow_mut() = Some(completion.clone());
        let reactions = std::mem::take(&mut *p.reactions.borrow_mut());
        if let Err(error) = &completion
            && !p.handled.get()
            && !matches!(error, Thrown::Interrupt)
        {
            let failure = normalize_error(error);
            self.unhandled.borrow_mut().insert(
                p.id,
                Diagnostic {
                    message: format!(
                        "Unhandled rejection from an un-awaited promise: {}",
                        failure.message
                    ),
                    ..failure
                },
            );
        }
        let _ = rt;
        for reaction in reactions {
            let settled = completion.clone();
            self.enqueue(move || reaction.run(settled));
        }
    }

    pub fn resolve_with(&self, rt: &Rt, promise: &Obj, resolution: Value, site: Option<Loc>) {
        if let Value::Object(o) = &resolution
            && Obj::ptr_eq(o, promise)
        {
            let cycle = locate(
                type_error("Chaining cycle detected: a promise cannot resolve with itself."),
                site,
            );
            return self.settle(rt, promise, Err(cycle));
        }
        let Value::Object(thenable) = &resolution else {
            return self.settle(rt, promise, Ok(resolution));
        };
        let then = match get(thenable, &PropKey::str("then")) {
            Ok(t) => t,
            Err(e) => return self.settle(rt, promise, Err(e)),
        };
        if then.js_typeof() != "function" {
            return self.settle(rt, promise, Ok(resolution));
        }
        let (promise, thenable) = (promise.clone(), thenable.clone());
        self.enqueue(move || thenable_job(promise, thenable, then));
    }

    /// Rejections no handler observed, in the order their promises were created. Host work that finished before the
    /// program did settles first, so its failures count even though no later job ran.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        loop {
            let settle = self.inbox.borrow_mut().pop_front();
            match settle {
                Some(settle) => settle(),
                None => break,
            }
        }
        self.unhandled.borrow().values().cloned().collect()
    }

    /// Stops host work still running: later completions settle nothing.
    pub fn interrupt(&self) {
        self.stopping.set(true);
        let hosts = std::mem::take(&mut *self.hosts.borrow_mut());
        self.host_live.set(0);
        drop(hosts);
    }

    /// Between REPL cells on a persistent session: drop leftover tasks/jobs/host work
    /// (host work a finished cell left running is interrupted, as in one-shot execution)
    /// but keep promise objects a program may still hold, and clear `stopping` so the
    /// next cell's host work can settle again. Unlike `teardown`, promise state and the
    /// intrinsic `then` are preserved.
    pub fn reset_between_cells(&self) {
        self.interrupt();
        let tasks = std::mem::take(&mut *self.tasks.borrow_mut());
        drop(tasks);
        let queue = std::mem::take(&mut *self.queue.borrow_mut());
        drop(queue);
        let inbox = std::mem::take(&mut *self.inbox.borrow_mut());
        drop(inbox);
        self.parked.borrow_mut().clear();
        self.task_results.borrow_mut().clear();
        self.running.borrow_mut().clear();
        self.pending.set(0);
        self.stopping.set(false);
    }

    /// Drops every task and job so the run's objects can be released.
    pub fn teardown(&self) {
        self.interrupt();
        let tasks = std::mem::take(&mut *self.tasks.borrow_mut());
        drop(tasks);
        let queue = std::mem::take(&mut *self.queue.borrow_mut());
        drop(queue);
        let inbox = std::mem::take(&mut *self.inbox.borrow_mut());
        drop(inbox);
        self.parked.borrow_mut().clear();
        self.task_results.borrow_mut().clear();
        self.intrinsic_then.borrow_mut().take();
    }

    // --- Await ---

    fn park(&self, task: TaskId, promise: &Obj, node: Option<Loc>) {
        let mut parked = self.parked.borrow_mut();
        parked.shift_remove(&task);
        parked.insert(
            task,
            Parked {
                promise: promise.clone(),
                node,
            },
        );
    }

    // The innermost stuck `await`: an outer one waits on the result of a parked async body, so prefer one that does
    // not. Bodies that wait on each other in a cycle leave no such await; any located one is then as good as another.
    fn stuck_await(&self) -> Option<Loc> {
        let parked = self.parked.borrow();
        let results = self.task_results.borrow();
        let waited: Vec<&Obj> = parked.keys().filter_map(|task| results.get(task)).collect();
        let located: Vec<&Parked> = parked.values().filter(|p| p.node.is_some()).collect();
        located
            .iter()
            .find(|p| !waited.iter().any(|r| Obj::ptr_eq(r, &p.promise)))
            .or(located.first())
            .and_then(|p| p.node)
    }

    // --- Driver ---

    /// Runs the program's body as the first job until it completes, then returns how it ended. Host work it started
    /// may still be running; `interrupt` stops it.
    pub fn run(&self, rt: &Rt, main: LocalBoxFuture<'static, Exit>) -> Outcome {
        let outcome: Rc<RefCell<Option<Exit>>> = Rc::new(RefCell::new(None));
        let slot = outcome.clone();
        self.spawn(Box::pin(async move {
            let exit = main.await;
            *slot.borrow_mut() = Some(exit);
        }));
        let mut steps: u32 = 0;
        loop {
            if let Some(exit) = outcome.borrow_mut().take() {
                return Outcome::Done(exit);
            }
            if rt.interrupt.fired.get() {
                return Outcome::Stopped;
            }
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(64) && stop_requested(rt) {
                return Outcome::Stopped;
            }
            let job = self.queue.borrow_mut().pop_front();
            if let Some(job) = job {
                job();
                continue;
            }
            let settle = self.inbox.borrow_mut().pop_front();
            if let Some(settle) = settle {
                settle();
                continue;
            }
            if self.host_live.get() > 0 {
                if stop_requested(rt) {
                    return Outcome::Stopped;
                }
                self.wait_host(rt.interrupt.deadline.get());
                continue;
            }
            let node = self.stuck_await();
            let stalled = Thrown::Pending(Rc::new(PendingThrow {
                error_type: ErrorType::Error,
                message: "The program is waiting on a promise that can never settle: nothing else is running, so nothing can resolve it. There are no timers or sleep, so don't wait or poll inside a program.".into(),
                node: RefCell::new(node),
                kind: DiagnosticKind::ExecutionFailure,
                suggestions: None,
                value: RefCell::new(None),
                unlocated: false,
            }));
            return Outcome::Done(Err(stalled));
        }
    }
}

pub(super) fn stop_requested(rt: &Rt) -> bool {
    rt.interrupt.cancelled.load(Ordering::Relaxed)
        || rt
            .interrupt
            .deadline
            .get()
            .is_some_and(|d| Instant::now() >= d)
}

// NewPromiseResolveThenableJob. Adopting a native promise through the intrinsic `then` takes the same jobs as calling
// it, and keeps the rejection as thrown so its diagnostic survives.
fn thenable_job(promise: Obj, thenable: Obj, then: Value) {
    let rt = super::super::rt();
    let resolving = rt.runner.resolving(&promise, None);
    let intrinsic = matches!((&then, &*rt.runner.intrinsic_then.borrow()), (Value::Object(t), Some(i)) if Obj::ptr_eq(t, i));
    if intrinsic && thenable.is_promise() {
        let r = resolving.clone();
        rt.runner.then(
            &thenable,
            Reaction::new(move |settled| {
                let rt = super::super::rt();
                r.settle_with(&rt, settled);
            }),
        );
        return;
    }
    let function = &rt.builtins.function;
    let (r1, r2) = (resolving.clone(), resolving.clone());
    let resolve = super::super::function::fn_(function, "", 1, move |rt, _, _, args| {
        r1.resolve(rt, super::super::function::arg(&args, 0));
        super::super::function::NResult::ok(Value::Undefined)
    });
    let reject = super::super::function::fn_(function, "", 1, move |rt, _, _, args| {
        r2.reject(rt, Thrown::Value(super::super::function::arg(&args, 0)));
        super::super::function::NResult::ok(Value::Undefined)
    });
    let rt2 = rt.clone();
    rt.runner.spawn(Box::pin(async move {
        let called = super::super::eval::call_value(
            &rt2,
            &then,
            Value::Object(thenable),
            vec![Value::Object(resolve), Value::Object(reject)],
            super::super::Site::default(),
        )
        .await;
        if let Err(error) = called {
            resolving.reject(&rt2, error);
        }
    }));
}

/// Await: suspends the innermost async body until `value` settles; a stall while it waits is reported at `node`.
pub async fn await_value(rt: &Rt, value: Value, node: Option<Loc>) -> JsResult<Value> {
    let runner = &rt.runner;
    let promise = runner.promise_resolve(rt, value)?;
    let Some(task) = runner.current() else {
        return Err(type_error("await is only valid in async functions."));
    };
    let slot: Rc<RefCell<Option<Exit>>> = Rc::new(RefCell::new(None));
    runner.park(task, &promise, node);
    let filled = slot.clone();
    runner.then(
        &promise,
        Reaction::new(move |settled| {
            let rt = super::super::rt();
            rt.runner.parked.borrow_mut().shift_remove(&task);
            *filled.borrow_mut() = Some(settled);
            rt.runner.poll_task(task);
        }),
    );
    suspend(slot).await
}

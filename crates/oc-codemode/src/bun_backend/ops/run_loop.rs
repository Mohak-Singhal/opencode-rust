//! The request loop: serves a worker's tool, extension, store and suspend messages until it returns a result.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use tokio::runtime::Handle;

use super::super::process::{can_keep_worker, worker_rusage};
use super::super::wire::{decode_result, failure, write_json_line};
use super::super::{
    CompletedMessage, DEFAULT_WORKER_CPU_LIMIT_SECONDS, DEFAULT_WORKER_MEMORY_LIMIT_BYTES,
    ExtensionSettled, NEXT_REQ_ID, PinnedWorker, PooledWorker, WorkerMessage, WorkerResponse,
    pool_sessions,
};
use crate::codemode::{ExecResult, ResolvedLimits};
use crate::host::Host;
use crate::interp::errors::{Diagnostic, DiagnosticKind};
use crate::tool_runtime::Prepared;
use crate::worker_rpc::{execute_extension_getter, execute_extension_rpc, execute_tool_rpc};

type SuspendReply = std::sync::mpsc::Sender<Result<Json, String>>;

/// State of one request on its worker, from the sent request to the returned result.
pub(super) struct RunLoop<'a> {
    pub(super) worker: PooledWorker,
    pub(super) tasks: Vec<tokio::task::JoinHandle<()>>,
    pub(super) handle: Handle,
    pub(super) completed_tx: mpsc::Sender<CompletedMessage>,
    pub(super) completed_rx: mpsc::Receiver<CompletedMessage>,
    /// Out-of-order session results, buffered by request id.
    pub(super) pending_results: HashMap<u64, Vec<Json>>,
    /// Suspend requests forwarded to this worker, by their request id.
    pub(super) suspend_forwarded: HashMap<u64, SuspendReply>,
    /// Our own result, held while forwarded suspends are still unanswered.
    pub(super) own_result: Option<Json>,
    pub(super) pid: u32,
    pub(super) start_cpu_ns: u64,
    pub(super) per_run_cpu_limit_seconds: u64,
    pub(super) per_run_cpu_limit_ns: u64,
    pub(super) deadline: Option<Instant>,
    pub(super) limits: ResolvedLimits,
    pub(super) pinned: bool,
    /// The op is `forget`, which releases the session pin.
    pub(super) forget: bool,
    pub(super) req_id: Option<u64>,
    pub(super) session_key: Option<String>,
    pub(super) reuse_enabled: bool,
    pub(super) pool: &'a Arc<Mutex<Option<PooledWorker>>>,
    pub(super) prepared: Arc<Prepared>,
    pub(super) host: Arc<dyn Host>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) functions: Arc<Mutex<crate::bun_host_values::FunctionRegistry>>,
    pub(super) session_store: Arc<dyn crate::repl::SessionStore>,
}

/// Where a worker result goes.
enum Routed {
    /// Answered a forwarded suspend or was buffered/stashed; keep waiting.
    Continue,
    /// The last forwarded suspend was answered and our own result was already stashed.
    SuspendsDone(Json),
    /// Our own result, ready to finish with.
    Own(Json),
}

impl RunLoop<'_> {
    pub(super) fn run(mut self) -> ExecResult {
        loop {
            if let Err(result) = self.check_limits() {
                return self.stop(result);
            }
            // Forward deposited suspend requests to this (pinned) worker.
            if self.pinned {
                self.forward_suspends();
            }
            if let Err(result) = self.reply_completed() {
                return self.stop(result);
            }
            self.tasks.retain(|task| !task.is_finished());
            match self.worker.rx.recv_timeout(Duration::from_millis(10)) {
                Ok(Ok(line)) => {
                    let message = match serde_json::from_str::<WorkerMessage>(&line) {
                        Ok(message) => message,
                        Err(error) => {
                            return self.stop(failure(&format!(
                                "Bun Code Mode worker sent an invalid message: {error}"
                            )));
                        }
                    };
                    match message {
                        WorkerMessage::Rpc {
                            id,
                            method,
                            payload,
                        } => {
                            if let Err(result) = self.on_rpc(id, method, payload) {
                                return self.stop(result);
                            }
                        }
                        WorkerMessage::Result {
                            result,
                            req_id: rid,
                        } => match self.route_result(result, rid) {
                            Routed::Continue => continue,
                            Routed::SuspendsDone(own) => return self.finish_after_suspends(own),
                            Routed::Own(result) => return self.finish(result),
                        },
                    }
                }
                Ok(Err(error)) => {
                    return self.stop(failure(&format!(
                        "Unable to read the Bun Code Mode worker result: {error}"
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return self.stop(failure("Bun Code Mode worker stopped without a result."));
                }
            }
        }
    }

    /// Terminates the worker, aborts in-flight host calls, and returns `result`.
    fn stop(self, result: ExecResult) -> ExecResult {
        let Self {
            worker,
            mut tasks,
            pinned,
            session_key,
            ..
        } = self;
        worker.terminate();
        // The pinned worker is gone; drop its checkout marker so a later
        // suspend does not deposit a waiter nobody can forward.
        if pinned && let Some(skey) = &session_key {
            let mut sessions = pool_sessions().lock();
            if sessions.get(skey).is_some_and(|pin| pin.inner.is_none()) {
                sessions.remove(skey);
            }
        }
        for task in tasks.drain(..) {
            task.abort();
        }
        result
    }

    fn abort_tasks(&mut self) {
        for task in self.tasks.drain(..) {
            task.abort();
        }
    }

    /// Cancellation, the deadline, and the worker's memory and CPU limits.
    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn check_limits(&self) -> Result<(), ExecResult> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(failure("Execution was cancelled."));
        }
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            return Err(ExecResult::Failure {
                error: Diagnostic::new(
                    DiagnosticKind::TimeoutExceeded,
                    format!(
                        "Execution timed out after {}ms.",
                        self.limits.timeout_ms.unwrap_or(0)
                    ),
                ),
                logs: None,
                truncated: false,
                tool_calls: Vec::new(),
            });
        }
        if let Some((phys_footprint, cpu_ns)) = worker_rusage(self.pid) {
            if phys_footprint > DEFAULT_WORKER_MEMORY_LIMIT_BYTES {
                return Err(failure(&format!(
                    "Bun Code Mode worker exceeded the {} MiB memory limit.",
                    DEFAULT_WORKER_MEMORY_LIMIT_BYTES / (1024 * 1024)
                )));
            }
            if cpu_ns.saturating_sub(self.start_cpu_ns) > self.per_run_cpu_limit_ns {
                return Err(failure(&format!(
                    "Bun Code Mode worker exceeded the {}s CPU time limit.",
                    self.per_run_cpu_limit_seconds
                )));
            }
        }
        Ok(())
    }

    /// Sends the suspend requests deposited for this session to the worker and remembers where to reply.
    fn forward_suspends(&mut self) {
        let Some(skey) = &self.session_key else {
            return;
        };
        let waiters: Vec<(String, SuspendReply)> = {
            let mut sessions = pool_sessions().lock();
            match sessions.get_mut(skey) {
                Some(pin) => pin.suspend_waiters.drain().collect::<Vec<_>>(),
                None => Vec::new(),
            }
        };
        for (run_id, sender) in waiters {
            let sreq = NEXT_REQ_ID.fetch_add(1, Ordering::SeqCst);
            let line = serde_json::json!({
                "req_id": sreq,
                "op": "suspend",
                "session_id": skey,
                "run_id": run_id,
                "code": "",
                "timeout_ms": self.limits.timeout_ms,
                "bindings": [],
                "custom_globals": [],
                "extensions": [],
                "tools": [],
                "max_tool_calls": self.limits.max_tool_calls,
                "max_output_bytes": self.limits.max_output_bytes,
            });
            let sent = match self.worker.stdin.as_mut() {
                Some(stdin) => write_json_line(stdin, &line).is_ok() && stdin.flush().is_ok(),
                None => false,
            };
            if sent {
                self.suspend_forwarded.insert(sreq, sender);
            } else {
                let _ = sender.send(Err("Bun suspend forward failed.".into()));
            }
        }
        // Forwarded sibling cells share this worker (and its psychoscript session);
        // their results route back through the same suspend_forwarded map by req_id,
        // and finish() defers until forwarded replies drain.
        let forwards: Vec<super::super::ForwardWaiter> = {
            let mut sessions = pool_sessions().lock();
            match sessions.get_mut(skey) {
                Some(pin) => std::mem::take(&mut pin.forward_waiters),
                None => Vec::new(),
            }
        };
        for fwd in forwards {
            let sent = match self.worker.stdin.as_mut() {
                Some(stdin) => write_json_line(stdin, &fwd.line).is_ok() && stdin.flush().is_ok(),
                None => false,
            };
            if sent {
                self.suspend_forwarded.insert(fwd.req_id, fwd.reply);
            } else {
                let _ = fwd.reply.send(Err("Bun cell forward failed.".into()));
            }
        }
    }

    /// Writes the results of finished host calls back to the worker.
    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn reply_completed(&mut self) -> Result<(), ExecResult> {
        while let Ok(message) = self.completed_rx.try_recv() {
            let write_ok = {
                let Some(stdin) = self.worker.stdin.as_mut() else {
                    return Err(failure("Bun Code Mode worker stdin was unavailable."));
                };
                let result = match message {
                    CompletedMessage::Rpc { id, result } => write_json_line(
                        stdin,
                        &WorkerResponse {
                            message_type: "response",
                            id,
                            result,
                        },
                    ),
                    CompletedMessage::ExtensionSettled { call_id, result } => write_json_line(
                        stdin,
                        &ExtensionSettled {
                            message_type: "extension_settled",
                            call_id,
                            result,
                        },
                    ),
                };
                result.is_ok() && stdin.flush().is_ok()
            };
            if !write_ok {
                return Err(failure("Unable to reply to a Bun Code Mode host call."));
            }
        }
        Ok(())
    }

    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn on_rpc(&mut self, id: u64, method: String, payload: Json) -> Result<(), ExecResult> {
        if method == "tool_execute" {
            self.spawn_tool_call(id, payload);
            Ok(())
        } else if method == "extension_execute" {
            self.spawn_extension_call(id, payload)
        } else if method == "extension_getter" {
            let result = execute_extension_getter(payload, &self.functions);
            self.respond(
                id,
                result,
                "Unable to reply to a Bun Code Mode extension getter.",
            )
        } else if method == "store_get" || method == "store_put_batch" {
            let result = crate::worker_rpc::execute_store_rpc(
                &method,
                &payload,
                self.session_store.as_ref(),
            );
            self.respond(id, result, "Unable to reply to a Bun Code Mode store RPC.")
        } else {
            Err(failure(&format!(
                "Unknown Bun Code Mode worker RPC method '{method}'."
            )))
        }
    }

    fn spawn_tool_call(&mut self, id: u64, payload: Json) {
        let task_prepared = self.prepared.clone();
        let task_host = self.host.clone();
        let task_cancelled = self.cancelled.clone();
        let task_tx = self.completed_tx.clone();
        let deadline = self.deadline;
        self.tasks.push(self.handle.spawn(async move {
            let result =
                execute_tool_rpc(payload, task_prepared, task_host, task_cancelled, deadline).await;
            let _ = task_tx.send(CompletedMessage::Rpc { id, result });
        }));
    }

    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn spawn_extension_call(&mut self, id: u64, payload: Json) -> Result<(), ExecResult> {
        let function_id = payload
            .get("function_id")
            .and_then(Json::as_u64)
            .unwrap_or(0);
        let function = self
            .functions
            .lock()
            .ok()
            .and_then(|registry| registry.functions.get(&function_id).cloned());
        let Some(function) = function else {
            return Err(failure(
                "Bun Code Mode worker called an unknown extension global.",
            ));
        };
        let task_host = self.host.clone();
        let task_cancelled = self.cancelled.clone();
        let task_functions = self.functions.clone();
        let task_tx = self.completed_tx.clone();
        let deadline = self.deadline;
        self.tasks.push(self.handle.spawn(async move {
            let call_id = payload.get("call_id").and_then(Json::as_u64).unwrap_or(0);
            let result = execute_extension_rpc(
                payload,
                function,
                task_host,
                task_cancelled,
                deadline,
                task_functions,
            )
            .await;
            let pending = result.pending;
            let _ = task_tx.send(CompletedMessage::Rpc {
                id,
                result: result.immediate,
            });
            if let Some(pending) = pending {
                let result = pending.await;
                let _ = task_tx.send(CompletedMessage::ExtensionSettled { call_id, result });
            }
        }));
        Ok(())
    }

    /// Answers a synchronous RPC; `unable` is the failure when the write fails.
    // reason: failures are the run's terminal ExecResult, returned by value like every other stop path.
    #[allow(clippy::result_large_err)]
    fn respond(&mut self, id: u64, result: Json, unable: &str) -> Result<(), ExecResult> {
        let write_ok = {
            let Some(stdin) = self.worker.stdin.as_mut() else {
                return Err(failure("Bun Code Mode worker stdin was unavailable."));
            };
            write_json_line(
                stdin,
                &WorkerResponse {
                    message_type: "response",
                    id,
                    result,
                },
            )
            .is_ok()
                && stdin.flush().is_ok()
        };
        if !write_ok {
            return Err(failure(unable));
        }
        Ok(())
    }

    fn route_result(&mut self, result: Json, rid: Option<u64>) -> Routed {
        if let Some(got) = rid
            && let Some(sender) = self.suspend_forwarded.remove(&got)
        {
            let _ = sender.send(Ok(result));
            if self.suspend_forwarded.is_empty()
                && let Some(own) = self.own_result.take()
            {
                return Routed::SuspendsDone(own);
            }
            return Routed::Continue;
        }
        if let (Some(want), Some(got)) = (self.req_id, rid)
            && want != got
        {
            // Out-of-order session completion (a sibling cell
            // finished first): buffer and keep waiting for ours.
            let slot = self.pending_results.entry(got).or_default();
            slot.push(result);
            return Routed::Continue;
        }
        if self.pinned && !self.suspend_forwarded.is_empty() {
            // Own result arrived before a forwarded suspend's
            // result: stash ours and keep routing until every
            // forwarded suspend is answered (leaf-1.2.4 demux).
            self.own_result = Some(result);
            return Routed::Continue;
        }
        Routed::Own(result)
    }

    /// Our stashed result after the last forwarded suspend was answered: keep the session pin.
    fn finish_after_suspends(mut self, own: Json) -> ExecResult {
        self.abort_tasks();
        let Self {
            mut worker,
            session_key,
            ..
        } = self;
        worker.runs_completed = worker.runs_completed.saturating_add(1);
        if let Some(skey) = &session_key {
            pin(skey, worker);
        } else {
            worker.finish_and_exit();
        }
        decode_result(own)
    }

    /// Our own result: keep or release the session pin, or return the worker to the pool, then decode.
    fn finish(mut self, result: Json) -> ExecResult {
        self.abort_tasks();
        let Self {
            mut worker,
            session_key,
            pinned,
            forget,
            reuse_enabled,
            pool,
            ..
        } = self;
        worker.runs_completed = worker.runs_completed.saturating_add(1);
        if pinned {
            // Retain the pin: the worker owns the psychoscript
            // session across ops. `forget` releases it.
            if forget {
                if let Some(skey) = &session_key {
                    pool_sessions().lock().remove(skey);
                }
                worker.terminate();
            } else if let Some(skey) = &session_key {
                pin(skey, worker);
            } else {
                worker.finish_and_exit();
            }
            return decode_result(result);
        }
        let can_pool =
            reuse_enabled && can_keep_worker(&mut worker, DEFAULT_WORKER_CPU_LIMIT_SECONDS);
        if can_pool
            && let Ok(mut slot) = pool.lock()
            && slot.is_none()
        {
            *slot = Some(worker);
            return decode_result(result);
        }
        if !worker.finish_and_exit() {
            return failure("Bun Code Mode worker exited unsuccessfully.");
        }
        decode_result(result)
    }
}

/// Keeps `worker` resident as the pin for session `skey`.
fn pin(skey: &str, worker: PooledWorker) {
    let mut sessions = pool_sessions().lock();
    sessions
        .entry(skey.to_string())
        .or_insert_with(|| PinnedWorker {
            inner: None,
            suspend_waiters: std::collections::HashMap::new(),
            forward_waiters: Vec::new(),
        })
        .put(worker);
}

//! `Query` lifecycle: spawn, stdio pumping and control-request handling
//! (extracted from `claude_agent/process.rs`; behavior-neutral relocation).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::options::Options;
use super::reader::Handlers;
use super::{
    Delivered, Exit, ProcessIo, Query, RunState, Write, build_command, initialize_request,
    request_id, signal, spawn_error, spawn_exit_watcher, spawn_stderr_tail, spawn_stdin_writer,
    track,
};
use crate::claude_agent::js;

impl Query {
    /// `query({prompt, options})`: spawns `claude` and writes `initialize`.
    pub fn start(options: Options) -> Arc<Query> {
        // The SDK version is injected into this child by `final_env`; do not mutate the
        // parent process environment from a potentially concurrent runtime task.
        let mut cmd = build_command(&options);
        let (exit_tx, exit_rx) = watch::channel(None);
        let (exited_tx, exited_rx) = watch::channel(false);
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let (writer, writes) = mpsc::unbounded_channel::<Write>();
        let (io, pid) = match cmd.spawn() {
            Err(error) => {
                let _ = exit_tx.send(Some(Exit::Code(-1)));
                let _ = exited_tx.send(true);
                (
                    ProcessIo {
                        stdout: None,
                        stderr_tail: stderr_tail.clone(),
                        exit: exit_rx,
                        spawn_error: Some(spawn_error(&options.executable, &error)),
                    },
                    None,
                )
            }
            Ok(mut child) => {
                let pid = child.id();
                track(pid);
                let stdout = child.stdout.take();
                let stdin = child.stdin.take();
                if let Some(stderr) = child.stderr.take() {
                    spawn_stderr_tail(stderr, stderr_tail.clone());
                }
                spawn_stdin_writer(stdin, writes);
                spawn_exit_watcher(child, pid, exit_tx, exited_tx);
                (
                    ProcessIo {
                        stdout,
                        stderr_tail: stderr_tail.clone(),
                        exit: exit_rx,
                        spawn_error: None,
                    },
                    pid,
                )
            }
        };
        let (init_tx, init_rx) = watch::channel(None);
        let (messages_tx, messages_rx) = mpsc::unbounded_channel();
        let query = Arc::new(Query {
            writer,
            pending: Mutex::new(HashMap::new()),
            closed: Mutex::new(None),
            init: init_rx,
            messages: tokio::sync::Mutex::new(messages_rx),
            run: Mutex::new(RunState::default()),
            run_ended: watch::channel(false).0,
            pid,
            exited: exited_rx,
            cleaned: AtomicBool::new(false),
            bidirectional: options.hooks.is_some() || options.tools.is_some(),
            sent: AtomicBool::new(false),
        });
        // `initialize` is always the first line written.
        let init = query.request_value(initialize_request(&options));
        tokio::spawn(async move {
            let _ = init_tx.send(Some(init.await));
        });
        let handlers = Arc::new(Handlers {
            pending: options.hooks.clone(),
            server: options.tools.clone(),
            inflight: Mutex::new(HashMap::new()),
        });
        let reader = query.clone();
        tokio::spawn(async move { reader.read(io, handlers, messages_tx).await });
        query
    }

    pub(super) fn write(&self, value: &Value) {
        let _ = self
            .writer
            .send(Write::Line(format!("{}\n", js::stringify(value))));
    }

    /// Sends a control request; resolves with Claude's `response` payload (`{}` when it has none).
    fn request_value(
        &self,
        request: Value,
    ) -> impl std::future::Future<Output = Result<Value, String>> + Send + 'static {
        let id = request_id();
        let (tx, rx) = oneshot::channel();
        let closed = self.closed.lock().clone();
        if closed.is_none() {
            self.pending.lock().insert(id.clone(), tx);
            self.write(&json!({ "request_id": id, "type": "control_request", "request": request }));
        }
        async move {
            if let Some(error) = closed {
                return Err(error);
            }
            match rx.await {
                Ok(result) => result,
                Err(_) => Err("Query closed before response received".into()),
            }
        }
    }

    pub async fn request(&self, request: Value) -> Result<Value, String> {
        self.request_value(request).await
    }

    /// `initializationResult()`.
    pub async fn initialization(&self) -> Result<Value, String> {
        let mut init = self.init.clone();
        loop {
            if let Some(result) = init.borrow_and_update().clone() {
                return result;
            }
            if init.changed().await.is_err() {
                return Err("Query closed before response received".into());
            }
        }
    }

    /// Writes a prompt message (`streamInput`: `verbatimPrompts` adds `client_composed`).
    pub fn send_user(&self, message: Value) {
        let mut message = message;
        if let Some(o) = message.as_object_mut() {
            o.insert("client_composed".into(), json!(true));
        }
        {
            let mut run = self.run.lock();
            run.result_received = false;
            if let Some(ceiling) = run.ceiling.take() {
                ceiling.abort();
            }
        }
        self.run_ended.send_replace(false);
        self.sent.store(true, Ordering::SeqCst);
        self.write(&message);
    }

    /// Whether a prompt message was written (`streamInput` counted one).
    pub fn sent_input(&self) -> bool {
        self.sent.load(Ordering::SeqCst)
    }

    /// The next delivered message; `None` once the end was taken.
    pub async fn next(&self) -> Option<Delivered> {
        self.messages.lock().await.recv().await
    }

    /// `waitForRunEnd`: resolves once the last turn's result was followed by `idle` (or immediately
    /// for a query without hooks or tools).
    pub async fn wait_run_end(&self) {
        if !self.bidirectional {
            return;
        }
        let mut ended = self.run_ended.subscribe();
        loop {
            if *ended.borrow_and_update() || self.cleaned.load(Ordering::SeqCst) {
                return;
            }
            if ended.changed().await.is_err() {
                return;
            }
        }
    }

    /// `transport.endInput()`.
    pub fn end_input(&self) {
        let _ = self.writer.send(Write::End);
    }

    /// Whether the process has exited.
    pub fn exited(&self) -> bool {
        *self.exited.borrow()
    }

    /// Waits for the process to exit.
    pub async fn wait_exit(&self) {
        let mut exited = self.exited.clone();
        while !*exited.borrow_and_update() {
            if exited.changed().await.is_err() {
                return;
            }
        }
    }

    /// `Query.close()` / `transport.close()`: end stdin and, if the process is still alive after
    /// 2 s, SIGTERM it (SIGKILL 5 s later).
    pub fn close(&self) {
        self.cleanup(None);
        self.end_input();
        let Some(pid) = self.pid else { return };
        if self.exited() {
            return;
        }
        let exited = self.exited.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2000)).await;
            if *exited.borrow() {
                return;
            }
            signal(pid, 15);
            tokio::time::sleep(Duration::from_millis(5000)).await;
            if !*exited.borrow() {
                signal(pid, 9);
            }
        });
    }
}

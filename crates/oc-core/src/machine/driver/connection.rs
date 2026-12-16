//! Attaching a machine connection and handling its messages and filesystem calls.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{oneshot, watch};

use super::{
    ActiveLink, ConnectionInput, DRAIN_GRACE, FsReplyPayload, MachineDriver, MachineError,
};
use crate::environment::EnvironmentError;
use crate::machine::wire;
use crate::machine::wire::{FileCallOp, FromWorker, FsCall, OutputStream, ProcessState, ToWorker};

impl MachineDriver {
    /// Synchronously installs `conn` as the current link and returns the async message-pump
    /// future so callers spawning the pump still have the link ready immediately upon return.
    pub fn attach(
        self: &Arc<Self>,
        conn: ConnectionInput,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let current = {
            let mut st = self.state.lock();
            let restarted = st
                .instance
                .as_deref()
                .is_some_and(|prev| prev != conn.hello.instance);
            if let Some(prev) = st.link.clone() {
                if restarted {
                    // A restarted instance fails the previous link (and any draining) at once
                    // (upstream driver.ts).
                    st.lose_link(&prev);
                    for old in st.draining.clone() {
                        st.lose_link(&old);
                    }
                } else if prev.pending_count() > 0 {
                    // Same-instance replacement: keep the previous link draining briefly so
                    // in-flight replies can still land (upstream `drainLink`).
                    st.draining.push(prev.clone());
                    spawn_drain_watcher(self.clone(), prev);
                } else {
                    st.lose_link(&prev);
                }
            }
            let (lost_tx, _) = watch::channel(false);
            let links = conn.hello.links.iter().cloned().collect::<HashSet<_>>();
            let current = Arc::new(ActiveLink {
                hello: conn.hello.clone(),
                describe: conn.describe,
                send: conn.send.clone(),
                calls: Mutex::new(HashMap::new()),
                inputs: Mutex::new(HashMap::new()),
                peers: Mutex::new(HashMap::new()),
                updates: Mutex::new(HashMap::new()),
                links: Mutex::new(links),
                lost_tx,
            });
            st.instance = Some(conn.hello.instance.clone());

            let listed: HashMap<String, _> = conn
                .hello
                .processes
                .iter()
                .map(|p| (p.id.clone(), p.clone()))
                .collect();

            // Clean up orphan processes unknown to this home.
            for entry in &conn.hello.processes {
                if st.processes.contains_key(&entry.id) {
                    continue;
                }
                if entry.state == ProcessState::Running {
                    let _ = current.send.send(ToWorker::Kill {
                        id: entry.id.clone(),
                        signal: "SIGKILL".to_string(),
                    });
                }
                let _ = current.send.send(ToWorker::Release {
                    id: entry.id.clone(),
                });
            }

            // Resume known processes or fail them if lost.
            let known_ids: Vec<String> = st.processes.keys().cloned().collect();
            for proc_id in known_ids {
                if let Some(entry) = listed.get(&proc_id)
                    && !restarted
                {
                    if let Some(proc_track) = st.processes.get_mut(&proc_id) {
                        proc_track.is_started = true;
                        if let Some(tx) = proc_track.started.take() {
                            let _ = tx.send(Ok(entry.pid));
                        }
                        let _ = current.send.send(ToWorker::Attach {
                            id: proc_id,
                            from: proc_track.delivered,
                        });
                    }
                    continue;
                }
                let is_started = st
                    .processes
                    .get(&proc_id)
                    .map(|p| p.is_started)
                    .unwrap_or(false);
                let id = st.id.clone();
                let msg = if is_started {
                    MachineError::ProcessLost {
                        machine: id,
                        restarted,
                    }
                    .to_string()
                } else if restarted {
                    MachineError::Unknown { machine: id }.to_string()
                } else {
                    MachineError::NotSent { machine: id }.to_string()
                };
                st.fail_process(&proc_id, &msg);
            }

            st.link = Some(current.clone());
            current
        };

        let this = self.clone();
        async move {
            let mut messages = conn.messages;
            let mut lost_rx = current.lost_tx.subscribe();
            loop {
                tokio::select! {
                    _ = lost_rx.changed() => {
                        if *lost_rx.borrow() {
                            break;
                        }
                    }
                    maybe = messages.recv() => {
                        let Some(msg) = maybe else {
                            break;
                        };
                        this.handle_message(&current, msg);
                    }
                }
            }

            let mut st = this.state.lock();
            st.lose_link(&current);
        }
    }

    /// Replaces the current link with a newly negotiated worker connection and drives its
    /// incoming message loop until EOF or replacement.
    pub async fn connect(self: &Arc<Self>, conn: ConnectionInput) {
        self.attach(conn).await;
    }

    pub(super) fn handle_message(&self, current: &Arc<ActiveLink>, msg: FromWorker) {
        let mut st = self.state.lock();
        let active = st.link.as_ref().is_some_and(|l| Arc::ptr_eq(l, current));
        let draining = st.draining.iter().any(|l| Arc::ptr_eq(l, current));
        if !active && !draining {
            return;
        }
        match msg {
            FromWorker::Hello { .. } => {}
            FromWorker::Stdin {
                id,
                req,
                ok,
                message,
            } => {
                let mut inputs = current.inputs.lock();
                if let Some((pid, _)) = inputs.get(&req)
                    && pid == &id
                    && let Some((_, tx)) = inputs.remove(&req)
                {
                    let res = if ok {
                        Ok(())
                    } else {
                        Err(message.unwrap_or_else(|| "stdin failed".into()))
                    };
                    let _ = tx.send(res);
                }
            }
            FromWorker::Fs {
                req,
                ok,
                result,
                error,
            } => {
                if let Some(tx) = current.calls.lock().remove(&req) {
                    let _ = tx.send(Ok(FsReplyPayload { ok, result, error }));
                }
            }
            FromWorker::Peer { req, ok, message } => {
                if let Some(tx) = current.peers.lock().remove(&req) {
                    let machine = st.id.clone();
                    let res = if ok {
                        Ok(())
                    } else {
                        Err(MachineError::PeerFailed {
                            machine,
                            reason: message.unwrap_or_else(|| "peer error".into()),
                        })
                    };
                    let _ = tx.send(res);
                }
            }
            FromWorker::PeerClosed { link } => {
                current.links.lock().remove(&link);
            }
            FromWorker::Update {
                req,
                ok,
                state,
                running_processes,
                active_forwards,
                reason,
                message,
            } => {
                // The answer resolves the request; later progress of the same update leaves it alone.
                if let Some(req) = req {
                    let reply = wire::UpdateReply {
                        ok,
                        state,
                        running_processes,
                        active_forwards,
                        reason,
                        message,
                    };
                    if let Some(tx) = current.updates.lock().remove(&req) {
                        let _ = tx.send((ok, reply));
                    }
                }
            }
            FromWorker::Started { id, pid } => {
                if let Some(proc_track) = st.processes.get_mut(&id) {
                    proc_track.is_started = true;
                    if let Some(tx) = proc_track.started.take() {
                        let _ = tx.send(Ok(pid));
                    }
                }
            }
            FromWorker::Failed {
                id,
                request,
                message,
            } => match request {
                wire::FailedRequest::Start => st.fail_process(&id, &message),
                wire::FailedRequest::Attach => {
                    let msg = MachineError::ProcessLost {
                        machine: st.id.clone(),
                        restarted: false,
                    }
                    .to_string();
                    st.fail_process(&id, &msg);
                }
                wire::FailedRequest::Kill => {
                    // A refused kill means the worker has no running process by
                    // that ID, and its exit may never have reached this
                    // connection: attaching again brings the exit, or a refused
                    // attach (2.5.1 driver.ts).
                    let from = st
                        .processes
                        .get(&id)
                        .map(|proc_track| proc_track.delivered)
                        .unwrap_or(0);
                    let _ = current.send.send(ToWorker::Attach {
                        id: id.clone(),
                        from,
                    });
                }
            },
            FromWorker::Output {
                id,
                stream,
                offset,
                data,
            } => {
                if let Some(proc_track) = st.processes.get_mut(&id) {
                    if offset > proc_track.delivered {
                        return;
                    }
                    let skip = proc_track.delivered - offset;
                    if skip < data.len() {
                        let fresh = data[skip..].to_vec();
                        proc_track.delivered += fresh.len();
                        match stream {
                            OutputStream::Stdout => {
                                let _ = proc_track.stdout_tx.send(fresh);
                            }
                            OutputStream::Stderr => {
                                let _ = proc_track.stderr_tx.send(fresh);
                            }
                        }
                    }
                }
            }
            FromWorker::Exit {
                id,
                bytes,
                code,
                signal,
            } => {
                if let Some(proc_track) = st.processes.get(&id)
                    && bytes > proc_track.delivered
                {
                    let _ = current.send.send(ToWorker::Attach {
                        id,
                        from: proc_track.delivered,
                    });
                    return;
                }
                if let Some(mut proc_track) = st.processes.remove(&id) {
                    let _ = current.send.send(ToWorker::Release { id });
                    if let Some(tx) = proc_track.exited.take() {
                        let _ = tx.send(Ok((code, signal)));
                    }
                }
            }
        }
    }

    pub(super) async fn fs_call(
        &self,
        path: &str,
        op: FileCallOp,
    ) -> Result<FsReplyPayload, EnvironmentError> {
        let (current, req, rx) = {
            let mut st = self.state.lock();
            let req = st.next_req();
            let Some(current) = st.link.clone() else {
                return Err(EnvironmentError::Failed {
                    path: path.to_string(),
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            };
            let (tx, rx) = oneshot::channel();
            current.calls.lock().insert(req, tx);
            if current.send.send(ToWorker::Fs(FsCall { req, op })).is_err() {
                current.calls.lock().remove(&req);
                return Err(EnvironmentError::Failed {
                    path: path.to_string(),
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            }
            (current, req, rx)
        };

        match rx.await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(err)) => Err(EnvironmentError::Failed {
                path: path.to_string(),
                message: err.to_string(),
            }),
            Err(_) => {
                current.calls.lock().remove(&req);
                Err(EnvironmentError::Failed {
                    path: path.to_string(),
                    message: MachineError::Unknown { machine: self.id() }.to_string(),
                })
            }
        }
    }
}

/// Loses a draining link once its pending RPCs settle, or when the drain grace
/// elapses — whichever comes first (upstream driver.ts `drained`/`DRAIN_GRACE`).
fn spawn_drain_watcher(driver: Arc<MachineDriver>, prev: Arc<ActiveLink>) {
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + DRAIN_GRACE;
        loop {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let mut st = driver.state.lock();
            if !st.draining.iter().any(|l| Arc::ptr_eq(l, &prev)) {
                break;
            }
            if prev.pending_count() == 0 || tokio::time::Instant::now() >= deadline {
                st.lose_link(&prev);
                break;
            }
        }
    });
}

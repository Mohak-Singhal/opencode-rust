//! Machine remote environment driver (`packages/core/src/machine/driver.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};

use crate::environment::{
    DirEntry, DriverOptions, EnvironmentDriver, EnvironmentError, FileInfo, ReadRange, SpawnOutput,
    SpawnSpec,
};

use super::frames::ConnectionInfo;
use super::wire::{
    self, FileCallOp, FromWorker, FsCall, FsError, Hello, MAX_STDIN_CHUNK_SIZE, OutputStream,
    ProcessState, ReadResult, ToWorker,
};

pub const START_GRACE: Duration = Duration::from_secs(5);
/// How long a worker has to answer an update request.
pub const UPDATE_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum MachineError {
    #[error("No worker is connected for machine {machine}")]
    NotSent { machine: String },
    #[error("Lost connection to machine {machine}")]
    Unknown { machine: String },
    #[error("Process on machine {machine} was lost (restarted={restarted})")]
    ProcessLost { machine: String, restarted: bool },
    #[error("Peer operation failed on machine {machine}: {reason}")]
    PeerFailed { machine: String, reason: String },
    #[error("{} is not a worker version. Use major.minor.patch, such as {}", serde_json::to_string(version).unwrap_or_default(), wire::WORKER_VERSION)]
    InvalidVersion { version: String },
    #[error("{machine}'s worker did not update: {}", detail.clone().unwrap_or_else(|| reason.clone()))]
    UpdateFailed {
        machine: String,
        reason: String,
        detail: Option<String>,
    },
    #[error("{machine}'s worker did not answer the update within {} seconds.", UPDATE_DEADLINE.as_secs())]
    UpdateTimeout { machine: String },
}

#[derive(Debug, Clone)]
pub enum PeerCommand {
    Accept {
        link: String,
        key: String,
    },
    Connect {
        link: String,
        key: String,
    },
    Close {
        link: String,
    },
    Send {
        link: String,
        token: String,
        path: String,
    },
    Receive {
        link: String,
        token: String,
        path: String,
    },
    Allow {
        link: String,
        token: String,
        port: u16,
    },
    Forward {
        link: String,
        token: String,
        port: u16,
    },
    Revoke {
        token: String,
    },
}

pub struct ConnectionInput {
    pub hello: Hello,
    pub describe: Option<ConnectionInfo>,
    pub send: mpsc::UnboundedSender<ToWorker>,
    pub messages: mpsc::UnboundedReceiver<FromWorker>,
}

/// What a worker answered an update with: where the update is, and the work in progress it waits for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateResult {
    pub version: String,
    pub state: wire::UpdateState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_processes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_forwards: Option<u32>,
}

type UpdateWaiters = HashMap<u64, oneshot::Sender<(bool, wire::UpdateReply)>>;

type StdinWaiterMap = HashMap<u64, (String, oneshot::Sender<Result<(), String>>)>;
type ExitResultSender = oneshot::Sender<Result<(Option<i32>, Option<String>), String>>;
type ExitResultReceiver = oneshot::Receiver<Result<(Option<i32>, Option<String>), String>>;

struct ActiveLink {
    hello: Hello,
    describe: Option<ConnectionInfo>,
    send: mpsc::UnboundedSender<ToWorker>,
    calls: Mutex<HashMap<u64, oneshot::Sender<Result<FsReplyPayload, MachineError>>>>,
    inputs: Mutex<StdinWaiterMap>,
    peers: Mutex<HashMap<u64, oneshot::Sender<Result<(), MachineError>>>>,
    updates: Mutex<UpdateWaiters>,
    links: Mutex<HashSet<String>>,
    lost_tx: watch::Sender<bool>,
}

#[derive(Debug)]
struct FsReplyPayload {
    ok: bool,
    result: Option<Value>,
    error: Option<FsError>,
}

struct ProcessTrack {
    started: Option<oneshot::Sender<Result<u32, String>>>,
    stdout_tx: mpsc::UnboundedSender<Vec<u8>>,
    stderr_tx: mpsc::UnboundedSender<Vec<u8>>,
    exited: Option<ExitResultSender>,
    delivered: usize,
    is_started: bool,
}

pub struct RunningProcess {
    pub pid_rx: oneshot::Receiver<Result<u32, String>>,
    pub stdout: mpsc::UnboundedReceiver<Vec<u8>>,
    pub stderr: mpsc::UnboundedReceiver<Vec<u8>>,
    pub exit_rx: ExitResultReceiver,
}

struct State {
    id: String,
    link: Option<Arc<ActiveLink>>,
    instance: Option<String>,
    req: u64,
    processes: HashMap<String, ProcessTrack>,
}

impl State {
    fn next_req(&mut self) -> u64 {
        self.req += 1;
        self.req
    }

    fn fail_process(&mut self, process_id: &str, message: &str) {
        if let Some(mut p) = self.processes.remove(process_id) {
            if let Some(tx) = p.started.take() {
                let _ = tx.send(Err(message.to_string()));
            }
            if let Some(tx) = p.exited.take() {
                let _ = tx.send(Err(message.to_string()));
            }
        }
    }

    fn lose_link(&mut self, current: &Arc<ActiveLink>) {
        if self.link.as_ref().is_some_and(|l| Arc::ptr_eq(l, current)) {
            self.link = None;
        }
        let _ = current.lost_tx.send(true);
        let calls: Vec<_> = current.calls.lock().drain().collect();
        for (_, tx) in calls {
            let _ = tx.send(Err(MachineError::Unknown {
                machine: self.id.clone(),
            }));
        }
        let inputs: Vec<_> = current.inputs.lock().drain().collect();
        for (_, (_, tx)) in inputs {
            let _ = tx.send(Err(format!(
                "Lost connection to {}. The stdin operation's outcome is unknown.",
                self.id
            )));
        }
        current.updates.lock().clear();
        let peers: Vec<_> = current.peers.lock().drain().collect();
        for (_, tx) in peers {
            let _ = tx.send(Err(MachineError::Unknown {
                machine: self.id.clone(),
            }));
        }
        current.links.lock().clear();
    }
}

pub struct MachineDriver {
    state: Arc<Mutex<State>>,
}

impl MachineDriver {
    pub fn new(id: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(State {
                id: id.into(),
                link: None,
                instance: None,
                req: 0,
                processes: HashMap::new(),
            })),
        })
    }

    pub fn id(&self) -> String {
        self.state.lock().id.clone()
    }

    pub fn hello(&self) -> Option<Hello> {
        self.state.lock().link.as_ref().map(|l| l.hello.clone())
    }

    pub fn describe(&self) -> Option<ConnectionInfo> {
        self.state
            .lock()
            .link
            .as_ref()
            .and_then(|l| l.describe.clone())
    }

    pub fn links(&self) -> HashSet<String> {
        self.state
            .lock()
            .link
            .as_ref()
            .map(|l| l.links.lock().clone())
            .unwrap_or_default()
    }

    pub fn close(&self, reason: &str) {
        let mut st = self.state.lock();
        if let Some(cur) = st.link.clone() {
            st.lose_link(&cur);
        }
        let ids: Vec<String> = st.processes.keys().cloned().collect();
        for pid in ids {
            st.fail_process(&pid, reason);
        }
    }

    /// Synchronously installs `conn` as the current link and returns the async message-pump
    /// future so callers spawning the pump still have the link ready immediately upon return.
    pub fn attach(
        self: &Arc<Self>,
        conn: ConnectionInput,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let current = {
            let mut st = self.state.lock();
            if let Some(prev) = st.link.clone() {
                st.lose_link(&prev);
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
            let restarted = st
                .instance
                .as_deref()
                .is_some_and(|prev| prev != conn.hello.instance);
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

    fn handle_message(&self, current: &Arc<ActiveLink>, msg: FromWorker) {
        let mut st = self.state.lock();
        if !st.link.as_ref().is_some_and(|l| Arc::ptr_eq(l, current)) {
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
                wire::FailedRequest::Kill => {}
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

    async fn fs_call(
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

    /// Asks the worker to update itself to `version` (`Machine.WORKER_VERSION` when absent) from its own update
    /// source. When `version` is absent and the worker already reports `WORKER_VERSION` or newer, returns
    /// `"up-to-date"`. A worker without a connection fails `NotSent`.
    pub async fn update(
        &self,
        version: Option<String>,
        mode: Option<wire::UpdateMode>,
    ) -> Result<UpdateResult, MachineError> {
        let explicit = version.is_some();
        let target = version.unwrap_or_else(|| wire::WORKER_VERSION.to_string());
        if !wire::is_worker_version(&target) {
            return Err(MachineError::InvalidVersion { version: target });
        }
        let machine = self.id();
        let (current, req, rx) = {
            let mut st = self.state.lock();
            let req = st.next_req();
            let Some(current) = st.link.clone() else {
                return Err(MachineError::NotSent { machine });
            };
            let hello = current.hello.clone();
            let reported = hello.version.clone();
            let Some(reported) = reported else {
                return Err(MachineError::UpdateFailed {
                    machine,
                    reason: "unsupported".into(),
                    detail: Some(
                        "worker predates remote updates; update opencode-worker on that machine manually once"
                            .into(),
                    ),
                });
            };
            if !explicit && wire::at_least(&reported, wire::WORKER_VERSION) {
                return Ok(UpdateResult {
                    version: reported.clone(),
                    state: wire::UpdateState::UpToDate,
                    running_processes: None,
                    active_forwards: None,
                });
            }
            let (tx, rx) = oneshot::channel();
            current.updates.lock().insert(req, tx);
            if current
                .send
                .send(ToWorker::Update {
                    req,
                    version: target.clone(),
                    mode,
                })
                .is_err()
            {
                current.updates.lock().remove(&req);
                return Err(MachineError::NotSent { machine });
            }
            (current, req, rx)
        };

        let (accepted, reply) = match tokio::time::timeout(UPDATE_DEADLINE, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => {
                current.updates.lock().remove(&req);
                return Err(MachineError::Unknown { machine });
            }
            Err(_) => {
                current.updates.lock().remove(&req);
                return Err(MachineError::UpdateTimeout { machine });
            }
        };
        if !accepted || !reply.ok {
            return Err(MachineError::UpdateFailed {
                machine,
                reason: reply.reason.unwrap_or_else(|| "refused".into()),
                detail: reply.message,
            });
        }
        Ok(UpdateResult {
            version: target,
            // Every update the worker takes on starts by fetching the new version.
            state: reply.state.unwrap_or(wire::UpdateState::Downloading),
            running_processes: reply.running_processes,
            active_forwards: reply.active_forwards,
        })
    }

    pub async fn peer(&self, cmd: PeerCommand) -> Result<(), MachineError> {
        let (current, req, rx, track_link) = {
            let mut st = self.state.lock();
            let req = st.next_req();
            let Some(current) = st.link.clone() else {
                return Err(MachineError::NotSent {
                    machine: st.id.clone(),
                });
            };
            let (track, wire_msg) = match cmd {
                PeerCommand::Accept { link, key } => (
                    Some((true, link.clone())),
                    ToWorker::PeerAccept { req, link, key },
                ),
                PeerCommand::Connect { link, key } => (
                    Some((true, link.clone())),
                    ToWorker::PeerConnect { req, link, key },
                ),
                PeerCommand::Close { link } => (
                    Some((false, link.clone())),
                    ToWorker::PeerClose { req, link },
                ),
                PeerCommand::Send { link, token, path } => (
                    None,
                    ToWorker::PeerSend {
                        req,
                        link,
                        token,
                        path,
                    },
                ),
                PeerCommand::Receive { link, token, path } => (
                    None,
                    ToWorker::PeerReceive {
                        req,
                        link,
                        token,
                        path,
                    },
                ),
                PeerCommand::Allow { link, token, port } => (
                    None,
                    ToWorker::PeerAllow {
                        req,
                        link,
                        token,
                        port,
                    },
                ),
                PeerCommand::Forward { link, token, port } => (
                    None,
                    ToWorker::PeerForward {
                        req,
                        link,
                        token,
                        port,
                    },
                ),
                PeerCommand::Revoke { token } => (None, ToWorker::PeerRevoke { req, token }),
            };
            let (tx, rx) = oneshot::channel();
            current.peers.lock().insert(req, tx);
            if current.send.send(wire_msg).is_err() {
                current.peers.lock().remove(&req);
                return Err(MachineError::NotSent {
                    machine: st.id.clone(),
                });
            }
            (current, req, rx, track)
        };

        let res = match rx.await {
            Ok(inner) => inner,
            Err(_) => {
                current.peers.lock().remove(&req);
                Err(MachineError::Unknown { machine: self.id() })
            }
        };

        if res.is_ok()
            && let Some((add, link_id)) = track_link
        {
            let st = self.state.lock();
            if st
                .link
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &current))
            {
                let mut links = current.links.lock();
                if add {
                    links.insert(link_id);
                } else {
                    links.remove(&link_id);
                }
            }
        }

        res
    }

    async fn send_stdin_chunk(
        &self,
        process_id: &str,
        data: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let (current, req, rx) = {
            let mut st = self.state.lock();
            let req = st.next_req();
            let Some(current) = st.link.clone() else {
                return Err(MachineError::NotSent {
                    machine: st.id.clone(),
                }
                .to_string());
            };
            {
                let inputs = current.inputs.lock();
                if inputs.values().any(|(pid, _)| pid == process_id) {
                    return Err("stdin write already pending".to_string());
                }
            }
            let (tx, rx) = oneshot::channel();
            current
                .inputs
                .lock()
                .insert(req, (process_id.to_string(), tx));
            if current
                .send
                .send(ToWorker::Stdin {
                    id: process_id.to_string(),
                    req,
                    data,
                })
                .is_err()
            {
                current.inputs.lock().remove(&req);
                return Err(MachineError::NotSent {
                    machine: st.id.clone(),
                }
                .to_string());
            }
            (current, req, rx)
        };

        match rx.await {
            Ok(res) => res,
            Err(_) => {
                current.inputs.lock().remove(&req);
                Err(format!(
                    "Lost connection to {}. The stdin operation's outcome is unknown.",
                    self.id()
                ))
            }
        }
    }

    pub fn kill_process(&self, process_id: &str, signal: &str) {
        let st = self.state.lock();
        if let Some(current) = st.link.as_ref() {
            let _ = current.send.send(ToWorker::Kill {
                id: process_id.to_string(),
                signal: signal.to_string(),
            });
        }
    }
}

#[async_trait]
impl EnvironmentDriver for MachineDriver {
    fn options(&self) -> DriverOptions {
        DriverOptions {
            path: Some("posix".to_string()),
            shell: Some("sh".to_string()),
            home: self.hello().map(|h| h.home),
        }
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        if spec.argv.is_empty() {
            return Err(EnvironmentError::SpawnFailed {
                message: "argv must not be empty".to_string(),
            });
        }
        if spec.cwd.is_empty() {
            return Err(EnvironmentError::SpawnFailed {
                message: format!(
                    "a command without a working directory is not supported on {}",
                    self.id()
                ),
            });
        }

        let process_id = uuid::Uuid::new_v4().to_string();
        let (started_tx, mut started_rx) = oneshot::channel();
        let (exited_tx, exited_rx) = oneshot::channel();
        let (stdout_tx, mut stdout_rx) = mpsc::unbounded_channel();
        let (stderr_tx, mut stderr_rx) = mpsc::unbounded_channel();

        let (current, mut lost_rx) = {
            let mut st = self.state.lock();
            let Some(current) = st.link.clone() else {
                return Err(EnvironmentError::SpawnFailed {
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            };
            st.processes.insert(
                process_id.clone(),
                ProcessTrack {
                    started: Some(started_tx),
                    stdout_tx,
                    stderr_tx,
                    exited: Some(exited_tx),
                    delivered: 0,
                    is_started: false,
                },
            );
            let start_msg = ToWorker::Start {
                id: process_id.clone(),
                argv: spec.argv,
                cwd: spec.cwd,
                env: spec.env,
                stdin: spec.stdin.is_some(),
            };
            if current.send.send(start_msg).is_err() {
                st.processes.remove(&process_id);
                return Err(EnvironmentError::SpawnFailed {
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            }
            let lost_rx = current.lost_tx.subscribe();
            (current, lost_rx)
        };
        drop(current);

        // Wait for `started`, with START_GRACE if the link is lost mid-handshake.
        let pid_res = tokio::select! {
            res = &mut started_rx => res.map_err(|_| "start cancelled".to_string()).and_then(|r| r),
            _ = lost_rx.changed() => {
                tokio::select! {
                    res = &mut started_rx => res.map_err(|_| "start cancelled".to_string()).and_then(|r| r),
                    _ = tokio::time::sleep(START_GRACE) => {
                        let msg = MachineError::Unknown { machine: self.id() }.to_string();
                        self.state.lock().fail_process(&process_id, &msg);
                        Err(msg)
                    }
                }
            }
        };

        if let Err(message) = pid_res {
            self.state.lock().fail_process(&process_id, &message);
            return Err(EnvironmentError::SpawnFailed { message });
        }

        if let Some(stdin_bytes) = spec.stdin {
            for chunk in stdin_bytes.chunks(MAX_STDIN_CHUNK_SIZE) {
                if let Err(err) = self
                    .send_stdin_chunk(&process_id, Some(chunk.to_vec()))
                    .await
                {
                    self.kill_process(&process_id, "SIGTERM");
                    self.state.lock().fail_process(&process_id, &err);
                    return Err(EnvironmentError::SpawnFailed { message: err });
                }
            }
            if let Err(err) = self.send_stdin_chunk(&process_id, None).await {
                self.kill_process(&process_id, "SIGTERM");
                self.state.lock().fail_process(&process_id, &err);
                return Err(EnvironmentError::SpawnFailed { message: err });
            }
        }

        let (code, signal) = exited_rx
            .await
            .map_err(|_| EnvironmentError::SpawnFailed {
                message: MachineError::Unknown { machine: self.id() }.to_string(),
            })?
            .map_err(|message| EnvironmentError::SpawnFailed { message })?;

        let mut stdout = Vec::new();
        while let Ok(chunk) = stdout_rx.try_recv() {
            stdout.extend_from_slice(&chunk);
        }
        let mut stderr = Vec::new();
        while let Ok(chunk) = stderr_rx.try_recv() {
            stderr.extend_from_slice(&chunk);
        }

        Ok(SpawnOutput {
            code,
            signal,
            stdout,
            stderr,
        })
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Read {
                    path: path.to_string(),
                    range,
                },
            )
            .await?;
        let parsed: ReadResult =
            wire::decode_fs_result(path, "file", reply.ok, reply.result, reply.error)?;
        Ok((parsed.info, parsed.bytes))
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Write {
                    path: path.to_string(),
                    bytes: bytes.to_vec(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Append {
                    path: path.to_string(),
                    bytes: bytes.to_vec(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Stat {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_stat(path, reply.ok, reply.result, reply.error)
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::List {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_list(path, reply.ok, reply.result, reply.error)
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Remove {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                from,
                FileCallOp::Move {
                    from: from.to_string(),
                    to: to.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(from, reply.ok, reply.error)
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Mkdir {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::wire::{UpdateMode, UpdateState};

    /// Pumps of the machines each test attached; aborted when the test ends.
    static HANDLES: Mutex<Vec<tokio::task::JoinHandle<()>>> = Mutex::new(Vec::new());

    /// A machine whose worker is attached, and the messages the home sends it.
    fn attached(
        id: &str,
        version: Option<&str>,
    ) -> (
        Arc<MachineDriver>,
        mpsc::UnboundedSender<FromWorker>,
        mpsc::UnboundedReceiver<ToWorker>,
    ) {
        let driver = MachineDriver::new(id);
        let (send, sent) = mpsc::unbounded_channel::<ToWorker>();
        let (messages_tx, messages) = mpsc::unbounded_channel::<FromWorker>();
        // The pump runs for as long as the test's messages can arrive; dropping their sender ends it.
        let _keep_alive = messages_tx.clone();
        let pump = driver.attach(ConnectionInput {
            hello: Hello {
                protocol: super::wire::PROTOCOL,
                instance: "inst-1".into(),
                os: "linux".into(),
                arch: "x64".into(),
                home: "/root".into(),
                version: version.map(str::to_string),
                processes: Vec::new(),
                links: Vec::new(),
            },
            describe: None,
            send,
            messages,
        });
        // The pump must stay alive for the link's send half to accept messages.
        let handle = tokio::spawn(pump);
        HANDLES.lock().push(handle);
        (driver, messages_tx, sent)
    }

    #[test]
    fn versions_are_major_minor_patch() {
        assert!(wire::is_worker_version("0.2.0"));
        assert!(wire::is_worker_version("10.0.31"));
        assert!(!wire::is_worker_version("1.2"));
        assert!(!wire::is_worker_version("01.2.3"));
        assert!(!wire::is_worker_version("1.2.3-beta"));
        assert!(wire::at_least("0.2.0", "0.2.0"));
        assert!(wire::at_least("0.10.0", "0.2.9"));
        assert!(!wire::at_least("0.1.9", "0.2.0"));
        assert!(!wire::at_least("nonsense", "0.2.0"));
    }

    #[tokio::test]
    async fn update_sends_a_named_version_and_reports_the_workers_answer() {
        let (driver, worker, mut sent) = attached("alpha", Some("0.2.0"));
        let call = tokio::spawn(async move {
            driver
                .update(Some("0.3.1".into()), Some(UpdateMode::Force))
                .await
        });
        let req = match sent.recv().await.unwrap() {
            ToWorker::Update { req, version, mode } => {
                assert_eq!(version, "0.3.1");
                assert_eq!(mode, Some(UpdateMode::Force));
                req
            }
            other => panic!("expected an update request, got {other:?}"),
        };
        worker
            .send(FromWorker::Update {
                req: Some(req),
                ok: true,
                state: None,
                running_processes: Some(2),
                active_forwards: None,
                reason: None,
                message: None,
            })
            .unwrap();
        let result = call.await.unwrap().unwrap();
        // Every update the worker takes on starts by fetching the new version.
        assert_eq!(result.version, "0.3.1");
        assert_eq!(result.state, UpdateState::Downloading);
        assert_eq!(result.running_processes, Some(2));
    }

    #[tokio::test]
    async fn update_reports_refusals_timeouts_and_the_recommended_version() {
        // A worker already on the recommended version is not asked unless a version is named.
        let (driver, _worker, _sent) = attached("alpha", Some("0.2.0"));
        let result = driver.update(None, None).await.unwrap();
        assert_eq!(result.state, UpdateState::UpToDate);
        assert_eq!(result.version, "0.2.0");
        // A worker that predates remote updates can only be updated by hand.
        let (old, _worker, _sent) = attached("old", None);
        let err = old.update(None, None).await.unwrap_err();
        assert!(
            matches!(err, MachineError::UpdateFailed { reason, .. } if reason == "unsupported")
        );
        // A refused update carries the worker's reason and detail.
        let (refusing, worker, mut sent) = attached("beta", Some("0.2.0"));
        let call = tokio::spawn(async move { refusing.update(Some("0.4.0".into()), None).await });
        let req = match sent.recv().await.unwrap() {
            ToWorker::Update { req, .. } => req,
            other => panic!("expected an update request, got {other:?}"),
        };
        worker
            .send(FromWorker::Update {
                req: Some(req),
                ok: false,
                state: None,
                running_processes: None,
                active_forwards: None,
                reason: Some("locked".into()),
                message: Some("another update is running".into()),
            })
            .unwrap();
        let err = call.await.unwrap().unwrap_err();
        let MachineError::UpdateFailed { reason, detail, .. } = err else {
            panic!("expected an update failure, got {err:?}")
        };
        assert_eq!(reason, "locked");
        assert_eq!(detail.as_deref(), Some("another update is running"));
        // A machine with no worker is offline.
        let offline = MachineDriver::new("gamma");
        let err = offline.update(None, None).await.unwrap_err();
        assert!(matches!(err, MachineError::NotSent { .. }));
    }
}

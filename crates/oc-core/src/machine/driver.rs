//! Machine remote environment driver (`packages/core/src/machine/driver.ts`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot, watch};

use super::frames::ConnectionInfo;
use super::outbox::OutboundSender;
use super::wire::{self, FromWorker, FsError, Hello, ToWorker};

mod connection;
mod environment;

pub const START_GRACE: Duration = Duration::from_secs(5);
/// How long a replaced same-instance link keeps draining in-flight RPC replies before failing them
/// (upstream driver.ts `DRAIN_GRACE`).
pub const DRAIN_GRACE: Duration = Duration::from_secs(5);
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
    pub peer_key: Option<[u8; super::identity::KEY_BYTES]>,
    pub describe: Option<ConnectionInfo>,
    pub send: OutboundSender,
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
    send: OutboundSender,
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
    /// Replaced same-instance links kept briefly so their in-flight replies can land
    /// (upstream driver.ts `draining`).
    draining: Vec<Arc<ActiveLink>>,
    instance: Option<String>,
    req: u64,
    processes: HashMap<String, ProcessTrack>,
}

impl ActiveLink {
    /// RPCs still awaiting a reply on this link (fs calls, stdin waits, peer ops, updates).
    fn pending_count(&self) -> usize {
        self.calls.lock().len()
            + self.inputs.lock().len()
            + self.peers.lock().len()
            + self.updates.lock().len()
    }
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
        self.draining.retain(|l| !Arc::ptr_eq(l, current));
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
                draining: Vec::new(),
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
        for old in st.draining.clone() {
            st.lose_link(&old);
        }
        let ids: Vec<String> = st.processes.keys().cloned().collect();
        for pid in ids {
            st.fail_process(&pid, reason);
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

#[cfg(test)]
mod tests;

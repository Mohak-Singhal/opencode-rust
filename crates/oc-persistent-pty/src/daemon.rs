//! Daemon process model and IPC client (`persistent-pty/daemon.ts`).
//!
//! One [`DaemonTransport`] per server process. It lazily spawns
//! `opencode-pty daemon --runtime-dir <root> --name <id>`, discovers it through
//! `<root>/<id>/service.json`, keeps one long-lived authenticated *owner* connection
//! (`own`), sends one-shot framed requests on fresh connections, opens dedicated
//! subscription connections, and can prepare / adopt a restart handoff.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::handoff::Handoff;
use crate::wire::{Registration, StreamEvent};

mod attachment;
mod direct;
mod error;
mod lifecycle;
mod owner;
mod requests;
mod socket;
mod subscribe;

pub use self::attachment::{DaemonAttachment, DetachHandle, Replay};
use self::direct::terminate;
pub(crate) use self::direct::{discover_in, now_ms, one_shot};
pub use self::error::{DaemonError, ErrorKind};
use self::error::{error_kind, failure};
use self::owner::{Owner, OwnerCall, exchange, open_owner, owner_actor};
use self::socket::{Stream, connect_socket};
pub use self::subscribe::SubscribeInput;
use self::subscribe::{subscribe_raw, wait_raw};

const TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

/// Async binary resolver (`() => Promise<string>`).
pub type BinaryFn = Arc<dyn Fn() -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// Called for every stream event before it is delivered (used for auto-removal on exit).
pub type EventHook = Arc<dyn Fn(&StreamEvent) + Send + Sync>;

struct State {
    id: String,
    registration: Option<Registration>,
    owner: Option<Owner>,
    closed: bool,
    seq: u64,
    /// Set once a daemon we spawned turned out to speak another protocol.
    incompatible: Option<DaemonError>,
}

/// `DaemonTransport`.
pub struct DaemonTransport {
    root: PathBuf,
    binary: BinaryFn,
    state: Arc<Mutex<State>>,
    startup: tokio::sync::Mutex<()>,
}

impl Drop for DaemonTransport {
    fn drop(&mut self) {
        self.close();
    }
}

impl DaemonTransport {
    /// `makeDaemonTransport(root, initialID, binary, inherited)`. Adoption failures of an
    /// inherited handoff are logged and abandoned; construction itself never fails.
    pub async fn new(
        root: PathBuf,
        initial_id: String,
        binary: BinaryFn,
        inherited: Option<Handoff>,
    ) -> Self {
        let transport = Self {
            root,
            binary,
            state: Arc::new(Mutex::new(State {
                id: initial_id,
                registration: None,
                owner: None,
                closed: false,
                seq: 0,
                incompatible: None,
            })),
            startup: tokio::sync::Mutex::new(()),
        };
        if let Some(inherited) = inherited {
            transport.adopt(inherited).await;
        }
        transport
    }

    /// Finalizer: destroy the owner socket. Terminals are not terminated by the server, but the
    /// daemon stops when its owner disconnects without a prepared handoff.
    pub fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.owner = None;
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Current daemon name (`<root>/<id>`).
    pub fn id(&self) -> String {
        self.state.lock().id.clone()
    }

    /// Runtime directory `<root>/<id>`.
    pub fn directory(&self) -> PathBuf {
        self.root.join(self.id())
    }

    pub fn is_owner(&self) -> bool {
        self.state.lock().owner.is_some()
    }
}

#[cfg(test)]
mod tests;

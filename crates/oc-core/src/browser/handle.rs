//! Per-location browser instances, call handles and the guards that release them.

use super::failure::BrowserResult;
use super::machine::{ConnectionState, Event, Outcome};
use super::requests::Target;
use super::{Browsers, egress, tunnel};
use oc_schema::types::LocationRef;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

/// One `attach` call's handle: its tunnels and how it ended.
pub(super) struct Handle {
    pub(super) end: watch::Sender<Option<Outcome>>,
    pub(super) tunnels: tunnel::Tunnels,
    pub(super) stream_policy: Arc<tokio::sync::Mutex<egress::Policy>>,
    pub(super) stream_generation: AtomicU64,
    pub(super) stream_cancel: Mutex<Option<CancellationToken>>,
}

impl Handle {
    pub(super) fn new() -> Self {
        Handle {
            end: watch::channel(None).0,
            tunnels: tunnel::Tunnels::new(),
            stream_policy: Arc::new(tokio::sync::Mutex::new(egress::Policy::default())),
            stream_generation: AtomicU64::new(0),
            stream_cancel: Mutex::new(None),
        }
    }

    pub(super) fn finish(&self, outcome: Outcome) {
        self.stream_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(cancel) = self.stream_cancel.lock().take() {
            cancel.cancel();
        }
        self.tunnels.dispose();
        self.end.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(outcome);
            true
        });
    }

    pub(super) async fn ended(&self) -> Outcome {
        let mut rx = self.end.subscribe();
        loop {
            if let Some(outcome) = *rx.borrow_and_update() {
                return outcome;
            }
            if rx.changed().await.is_err() {
                return Outcome::Closed;
            }
        }
    }
}

/// The plugin instance of one location (`BrowserConnection.make`): the machine's state, the handles of its
/// `attach` calls by attempt and the waiting requests.
pub(super) struct Instance {
    pub(super) key: String,
    pub(super) location: LocationRef,
    /// The location's RPC service closed (`Rpc.close`): every call fails `rpc.unavailable`.
    pub(super) closed: CancellationToken,
    /// The machine; effects run while it is held, so controls reach the bus in transition order.
    pub(super) machine: Mutex<ConnectionState>,
    pub(super) attachments: Mutex<HashMap<u64, Arc<Handle>>>,
    pub(super) requests: Mutex<HashMap<String, oneshot::Sender<Result<BrowserResult, String>>>>,
    pub(super) stream_tunnel_enabled: AtomicBool,
}

pub(super) struct RequestGuard<'a> {
    pub(super) browsers: Arc<Browsers>,
    pub(super) target: &'a Target,
    pub(super) request: String,
    pub(super) settled: bool,
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            let event = Event::RequestCancelled {
                session: self.target.session.clone(),
                connection: self.target.connection.clone(),
                request: self.request.clone(),
            };
            self.browsers.dispatch(&self.target.instance, event);
        }
        self.target.instance.requests.lock().remove(&self.request);
    }
}

pub(super) struct AttachRelease {
    pub(super) browsers: Arc<Browsers>,
    pub(super) instance: Arc<Instance>,
    pub(super) session: String,
    pub(super) attempt: u64,
}

impl Drop for AttachRelease {
    fn drop(&mut self) {
        let event = Event::AttachClosed {
            session: self.session.clone(),
            attempt: self.attempt,
        };
        self.browsers.dispatch(&self.instance, event);
    }
}

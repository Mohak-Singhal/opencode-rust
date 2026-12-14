//! Shared slots: holders, outcomes and the events a slot's connection reports.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::sync::watch;

use crate::link::{AuthProvider, Kind, Link, LinkEvents, Lock};
use crate::protocol::ElicitationHandler;
use crate::types::Status;

use super::{Inner, McpPool};

/// A Location holding a shared connection. The pool reaches Locations only through the holders registered right
/// now, never through the one that opened the connection.
pub struct Holder {
    pub(super) auth_provider: AuthProvider,
    pub(super) elicitation: Arc<dyn ElicitationHandler>,
    pub(super) closed: Box<dyn Fn(String) + Send + Sync>,
    pub(super) changed: Box<dyn Fn(Kind) + Send + Sync>,
}

#[derive(Clone)]
pub(super) enum Outcome {
    Connected,
    Private,
    Failed(Status),
}

pub(super) struct Slot {
    pub(super) key: String,
    pub(super) name: String,
    pub(super) link: std::sync::OnceLock<Arc<Link>>,
    pub(super) holders: Mutex<Vec<Arc<Holder>>>,
    pub(super) lock: Lock,
    pub(super) outcome: watch::Sender<Option<Outcome>>,
    pub(super) started: AtomicBool,
    pub(super) connected: AtomicBool,
}

impl Slot {
    pub(super) fn link(&self) -> &Arc<Link> {
        self.link
            .get()
            .expect("link is set right after construction, before the slot is shared")
    }

    /// `Deferred.succeed`: the first outcome wins.
    pub(super) fn settle(&self, outcome: Outcome) {
        self.outcome.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(outcome);
            true
        });
    }

    pub(super) fn holders(&self) -> Vec<Arc<Holder>> {
        self.holders.lock().clone()
    }
}

/// A Location's hold on a shared slot.
pub(super) struct Claim {
    pub(super) slot: Arc<Slot>,
    pub(super) holder: Arc<Holder>,
}

impl Slot {
    pub(super) async fn outcome(&self) -> Outcome {
        let mut outcome = self.outcome.subscribe();
        let settled = outcome.wait_for(Option::is_some).await.map(|o| o.clone());
        match settled {
            Ok(Some(outcome)) => outcome,
            _ => Outcome::Failed(Status::failed("MCP pool closed")),
        }
    }
}

/// The shared connection's events.
pub(super) struct SlotEvents {
    pub(super) pool: Weak<Inner>,
    pub(super) slot: Weak<Slot>,
}

impl SlotEvents {
    fn parts(&self) -> Option<(McpPool, Arc<Slot>)> {
        Some((
            McpPool {
                inner: self.pool.upgrade()?,
            },
            self.slot.upgrade()?,
        ))
    }
}

#[async_trait]
impl LinkEvents for SlotEvents {
    async fn connecting(&self) {}
    async fn connected(&self) {}

    /// A server that answered but refused the pooled handshake, such as one that wants roots, may still accept the
    /// Location's own connection; anything unreachable would only fail again.
    async fn failed(&self, failure: Status, answered: bool) {
        let Some((pool, slot)) = self.parts() else {
            return;
        };
        pool.detach(&slot.key, &slot);
        if answered {
            pool.inner.unpoolable.lock().insert(slot.key.clone());
            let error = match &failure {
                Status::Failed { error } | Status::NeedsAuth { error } => error.clone(),
                _ => String::new(),
            };
            tracing::warn!(server = %slot.name, error = %error, "mcp pool ignored: server refused the shared connection");
        }
        slot.settle(if answered {
            Outcome::Private
        } else {
            Outcome::Failed(failure)
        });
    }

    async fn legacy(&self, version: Option<String>) {
        let Some((pool, slot)) = self.parts() else {
            return;
        };
        pool.detach(&slot.key, &slot);
        pool.inner.unpoolable.lock().insert(slot.key.clone());
        pool.inner.legacy.lock().insert(slot.key.clone());
        tracing::warn!(server = %slot.name, version = ?version, "mcp pool ignored: server speaks an older protocol");
        slot.settle(Outcome::Private);
    }

    async fn settled(&self) {}

    async fn closed(&self, reason: String) {
        let Some((pool, slot)) = self.parts() else {
            return;
        };
        pool.detach(&slot.key, &slot);
        let holders: Vec<Arc<Holder>> = std::mem::take(&mut *slot.holders.lock());
        slot.link().stop().await;
        for holder in holders {
            (holder.closed)(reason.clone());
        }
    }

    async fn changed(&self, kind: Kind) {
        let Some(slot) = self.slot.upgrade() else {
            return;
        };
        if slot.connected.load(Ordering::SeqCst) {
            for holder in slot.holders() {
                (holder.changed)(kind);
            }
        }
    }
}

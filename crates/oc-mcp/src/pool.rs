//! MCP connection pooling (`packages/core/src/mcp/pool.ts`, `McpPool`): one connection to a server shared by every
//! Location in this process that configures it identically (`pool: true`).
//!
//! Each start joins the connection other Locations hold under the same key, or opens it, and each stop lets go of
//! it; the last to let go closes it. A server that negotiates the legacy protocol, or that answers but refuses or
//! breaks the pooled handshake, is never shared: the Location connects on its own, exactly as it would unpooled, and
//! every later start for that key skips straight to that.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::config::{Protocol, ServerConfig};
use crate::link::{AuthProvider, Link, LinkInput, Lock, Spawn};
use crate::types::{ClientInfo, Status};

mod elicitation;
mod key;
mod pooled;
mod slot;

use self::elicitation::{Cancel, Named, Shared};
pub use self::key::{KeyInput, Select, Selection, key};
pub use self::pooled::{PoolInput, Pooled};
pub use self::slot::Holder;
use self::slot::{Claim, Outcome, Slot, SlotEvents};

#[derive(Default)]
struct Inner {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    /// Keys whose server negotiated legacy or refused the pooled handshake. Kept for the life of the process.
    unpoolable: Mutex<HashSet<String>>,
    /// The subset that negotiated legacy. Their private connections skip the 2026-07-28 probe; a refusal proves
    /// nothing about the protocol, so those keep the configured one.
    legacy: Mutex<HashSet<String>>,
    /// Names of local servers already warned about for having no cwd, which keeps each project's folder in the key.
    unfixed: Mutex<HashSet<String>>,
}

/// The process-wide pool (`McpPool.Service`, a global node). Cheap to clone.
#[derive(Clone, Default)]
pub struct McpPool {
    inner: Arc<Inner>,
}

/// What a shared connection takes from the Location that opens it: only data, since the connection outlives that
/// Location's claim.
struct Opening {
    name: String,
    config: ServerConfig,
    directory: PathBuf,
    client_info: ClientInfo,
    mcp_events: bool,
    mcp_skills: bool,
}

impl McpPool {
    pub fn new() -> McpPool {
        McpPool::default()
    }

    fn unpoolable(&self, key: &str) -> bool {
        self.inner.unpoolable.lock().contains(key)
    }

    fn detach(&self, key: &str, slot: &Arc<Slot>) {
        let mut slots = self.inner.slots.lock();
        if slots.get(key).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            slots.remove(key);
        }
    }

    /// How many shared connections are open or opening (tests).
    pub fn open_slots(&self) -> usize {
        self.inner.slots.lock().len()
    }

    fn open(&self, key: &str, input: Opening) -> Arc<Slot> {
        let slot = Arc::new(Slot {
            key: key.to_string(),
            name: input.name.clone(),
            link: std::sync::OnceLock::new(),
            holders: Mutex::new(Vec::new()),
            lock: Lock::default(),
            outcome: watch::channel(None).0,
            started: AtomicBool::new(false),
            connected: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&slot);
        // Every holder of a key presents the same credential, so any of them can build the provider.
        let auth: AuthProvider = {
            let weak = weak.clone();
            Arc::new(move || {
                let first = weak
                    .upgrade()
                    .and_then(|slot| slot.holders.lock().first().map(|h| h.auth_provider.clone()));
                match first {
                    Some(provider) => provider(),
                    None => Box::pin(async { Ok(None) }),
                }
            })
        };
        let link = Link::new(LinkInput {
            name: input.name,
            config: input.config,
            directory: input.directory,
            shared: true,
            client_info: input.client_info,
            mcp_events: input.mcp_events,
            mcp_skills: input.mcp_skills,
            auth_provider: auth,
            elicitation: Some(Arc::new(Shared { slot: weak.clone() })),
            lock: slot.lock.clone(),
            callbacks: Arc::new(Spawn),
            fork: Arc::new(Spawn),
            events: Arc::new(SlotEvents {
                pool: Arc::downgrade(&self.inner),
                slot: weak,
            }),
        });
        let _ = slot.link.set(link);
        self.inner
            .slots
            .lock()
            .insert(key.to_string(), slot.clone());
        slot
    }

    /// Starts the shared attempt: once, and once a holder is registered, since it reads its OAuth provider from the
    /// holders.
    fn connect(&self, slot: &Arc<Slot>) {
        if slot.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let (pool, slot) = (self.clone(), slot.clone());
        tokio::spawn(async move {
            let attempt = std::panic::AssertUnwindSafe(async {
                let _guard = slot.lock.lock().await;
                slot.link().start().await;
                // A failed or legacy start already settled the outcome.
                if slot.link().client().is_none() {
                    return;
                }
                slot.connected.store(true, Ordering::SeqCst);
                slot.settle(Outcome::Connected);
            })
            .catch_unwind()
            .await;
            // Holders wait on the outcome, so an attempt that dies still settles it.
            if let Err(panic) = attempt {
                pool.detach(&slot.key, &slot);
                let error = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "MCP pool attempt failed".to_string());
                slot.settle(Outcome::Failed(Status::Failed { error }));
            }
        });
    }

    /// Lets go of a claim. The last holder to let go closes the connection; a start nobody waits for any more
    /// finishes first, under the slot's lock, and is closed after.
    async fn release(&self, claim: Claim) {
        let Claim { slot, holder } = claim;
        let last = {
            let mut holders = slot.holders.lock();
            holders.retain(|h| !Arc::ptr_eq(h, &holder));
            holders.is_empty()
        };
        if !last {
            return;
        }
        self.detach(&slot.key, &slot);
        let _guard = slot.lock.lock().await;
        slot.link().stop().await;
    }

    /// Registers `holder` on the key's slot, opening it if needed, and starts its attempt. `None` when the key can't
    /// be shared.
    fn acquire(&self, key: &str, input: Opening, holder: &Arc<Holder>) -> Option<Claim> {
        if self.unpoolable(key) {
            return None;
        }
        let existing = self.inner.slots.lock().get(key).cloned();
        let slot = existing.unwrap_or_else(|| self.open(key, input));
        slot.holders.lock().push(holder.clone());
        self.connect(&slot);
        Some(Claim {
            slot,
            holder: holder.clone(),
        })
    }

    /// A Location's connection to a server that may be shared (`connection`).
    pub fn connection(&self, input: PoolInput) -> Arc<Pooled> {
        Pooled::new(self.clone(), input)
    }
}

/// `pooled` in `makeEntry`: whether a Location shares this server. Local servers run on the Location's execution
/// plane, so only Locations on the host share them (opencode-rs Locations always are).
pub fn pooled(config: &ServerConfig) -> bool {
    config.pool() && config.protocol() != Some(Protocol::Legacy)
}

/// Pooling offers 2026-07-28, the only revision a connection can be shared on: an unset `protocol` becomes `auto`.
pub fn effective_config(config: &ServerConfig) -> ServerConfig {
    let mut config = config.clone();
    if config.pool() && config.protocol().is_none() {
        config.set_protocol(Some(Protocol::Auto));
    }
    config
}

#[cfg(test)]
mod tests;

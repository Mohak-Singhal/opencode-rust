//! Per-server registry entries: connection attempt latches, the pooled/owned connection handle,
//! entry status, and the link callbacks that publish lifecycle events.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use futures::future::BoxFuture;
use parking_lot::Mutex;
use tokio::sync::watch;

use crate::config::ServerConfig;
use crate::connection::Connection;
use crate::error::McpError;
use crate::link::{Kind, Link, LinkEvents, Listed, Runner};
use crate::oauth;
use crate::pool::Pooled;
use crate::protocol::ElicitationHandler;
use crate::types::{McpEvent, Prompt, Status, Tool};

use super::{Inner, McpManager};

/// The connection attempt in flight: when it began and a latch that opens once it settles.
pub(super) struct Attempt {
    pub(super) started: tokio::time::Instant,
    pub(super) settled: watch::Sender<bool>,
}

impl Attempt {
    fn new(started: tokio::time::Instant) -> Self {
        Self {
            started,
            settled: watch::channel(false).0,
        }
    }
}

#[derive(Default)]
pub(super) struct EntryState {
    pub(super) status: Option<Status>,
    pub(super) attempt: Option<Attempt>,
}

/// A server's connection: its own, or a pooled one (`McpConnection.Connection`).
pub(super) enum Conn {
    Direct(Arc<Link>),
    Pooled(Arc<Pooled>),
}

impl Conn {
    fn client(&self) -> Option<Arc<Connection>> {
        match self {
            Conn::Direct(link) => link.client(),
            Conn::Pooled(pooled) => pooled.client(),
        }
    }

    fn tools(&self) -> Option<Listed> {
        match self {
            Conn::Direct(link) => link.tools(),
            Conn::Pooled(pooled) => pooled.tools(),
        }
    }

    fn prompts(&self) -> Option<Listed> {
        match self {
            Conn::Direct(link) => link.prompts(),
            Conn::Pooled(pooled) => pooled.prompts(),
        }
    }

    pub(super) fn start(&self) -> BoxFuture<'_, ()> {
        match self {
            Conn::Direct(link) => link.start(),
            Conn::Pooled(pooled) => pooled.start(),
        }
    }

    pub(super) fn stop(&self) -> BoxFuture<'_, ()> {
        match self {
            Conn::Direct(link) => link.stop(),
            Conn::Pooled(pooled) => pooled.stop(),
        }
    }

    /// Runs a request and, on session expiry, reconnects and retries once on the new client. A request through a
    /// shared connection brings this Location's elicitation handler along.
    pub(super) async fn recovering<T, F, Fut>(
        &self,
        client: Arc<Connection>,
        run: F,
    ) -> Result<T, McpError>
    where
        F: Fn(Arc<Connection>, Option<Arc<dyn ElicitationHandler>>) -> Fut,
        Fut: std::future::Future<Output = Result<T, McpError>>,
    {
        match self {
            Conn::Direct(link) => link.recovering(client, |c| run(c, None)).await,
            Conn::Pooled(pooled) => pooled.recovering(client, run).await,
        }
    }
}

pub(super) struct Entry {
    pub(super) config: ServerConfig,
    pub(super) integration_id: Option<String>,
    pub(super) state: Mutex<EntryState>,
    startup: watch::Sender<bool>,
    pub(super) conn: OnceLock<Conn>,
    /// The initial reconcile already announced this start's `pending` status, before `set_servers` returned.
    pub(super) announced: AtomicBool,
}

impl Entry {
    pub(super) fn new(
        name: &str,
        config: ServerConfig,
        started: tokio::time::Instant,
    ) -> Arc<Self> {
        let integration_id = match &config {
            ServerConfig::Remote(remote) if !remote.oauth_disabled() => {
                Some(oauth::integration_id(name, &remote.url))
            }
            _ => None,
        };
        Arc::new(Self {
            config,
            integration_id,
            state: Mutex::new(EntryState {
                status: Some(Status::Pending),
                attempt: Some(Attempt::new(started)),
            }),
            startup: watch::channel(false).0,
            conn: OnceLock::new(),
            announced: AtomicBool::new(false),
        })
    }

    pub(super) fn conn(&self) -> &Conn {
        self.conn
            .get()
            .expect("conn is set right after construction, before the entry is shared")
    }

    /// `connecting`: a server still pending from creation keeps the window that started with its entry.
    fn connecting(&self) {
        let mut state = self.state.lock();
        if state.attempt.is_none() || state.status != Some(Status::Pending) {
            state.attempt = Some(Attempt::new(tokio::time::Instant::now()));
        }
        state.status = Some(Status::Pending);
    }

    /// `settled`: the attempt ended, however it ended.
    fn settled(&self) {
        if let Some(attempt) = self.state.lock().attempt.take() {
            attempt.settled.send_replace(true);
        }
        self.open_startup();
    }

    pub(super) fn status(&self) -> Status {
        self.state.lock().status.clone().unwrap_or(Status::Pending)
    }

    pub(super) fn set_status(&self, status: Status) {
        self.state.lock().status = Some(status);
    }

    pub(super) fn connection(&self) -> Option<Arc<Connection>> {
        self.conn.get().and_then(Conn::client)
    }

    pub(super) fn open_startup(&self) {
        self.startup.send_replace(true);
    }

    pub(super) async fn await_startup(&self) {
        let mut rx = self.startup.subscribe();
        let _ = rx.wait_for(|open| *open).await;
    }

    /// The connection's tool list tagged for this server.
    pub(super) fn tools(&self, name: &str) -> Vec<Tool> {
        let codemode = self.config.codemode();
        let Some(listed) = self.conn.get().and_then(Conn::tools) else {
            return Vec::new();
        };
        listed
            .iter()
            .filter_map(|t| Tool::from_raw(name, codemode, t.clone()))
            .collect()
    }

    pub(super) fn prompts(&self, name: &str) -> Vec<Prompt> {
        let Some(listed) = self.conn.get().and_then(Conn::prompts) else {
            return Vec::new();
        };
        listed
            .iter()
            .filter_map(|p| Prompt::from_raw(name, p.clone()))
            .collect()
    }
}

/// What a server's connection reports to the registry (the `events` of `makeEntry`).
pub(super) struct EntryEvents {
    pub(super) manager: Weak<Inner>,
    pub(super) name: String,
    pub(super) entry: Weak<Entry>,
}

impl EntryEvents {
    fn parts(&self) -> Option<(McpManager, Arc<Entry>)> {
        Some((
            McpManager {
                inner: self.manager.upgrade()?,
            },
            self.entry.upgrade()?,
        ))
    }
}

#[async_trait]
impl LinkEvents for EntryEvents {
    async fn connecting(&self) {
        let Some((manager, entry)) = self.parts() else {
            return;
        };
        entry.connecting();
        // Announce the handshake so connect() and credential reconnects don't show a stale disabled/failed status for
        // the duration of the connection attempt. The initial reconcile announced the first one already.
        if entry.announced.swap(false, Ordering::SeqCst) {
            return;
        }
        manager.publish(McpEvent::StatusChanged {
            server: self.name.clone(),
        });
    }

    async fn connected(&self) {
        let Some((manager, entry)) = self.parts() else {
            return;
        };
        entry.set_status(Status::Connected);
        let tools = entry
            .conn
            .get()
            .and_then(Conn::tools)
            .map(|t| t.len())
            .unwrap_or_default();
        tracing::info!(server = %self.name, tools, "mcp connected");
        // Announce every list a consumer may read, since each reads them only on these events. A connection another
        // Location already holds has loaded its prompts, and no later change would tell this one; prompts still
        // loading read empty now and announce themselves later.
        let server = || self.name.clone();
        manager.publish(McpEvent::ToolsChanged { server: server() });
        manager.publish(McpEvent::ResourcesChanged { server: server() });
        manager.publish(McpEvent::PromptsChanged { server: server() });
        manager.publish(McpEvent::StatusChanged { server: server() });
    }

    async fn failed(&self, failure: Status, _answered: bool) {
        let Some((manager, entry)) = self.parts() else {
            return;
        };
        tracing::warn!(server = %self.name, status = ?failure, "mcp connect failed");
        entry.set_status(failure);
        manager.publish(McpEvent::StatusChanged {
            server: self.name.clone(),
        });
    }

    async fn settled(&self) {
        if let Some(entry) = self.entry.upgrade() {
            entry.settled();
        }
    }

    async fn closed(&self, reason: String) {
        let Some((manager, entry)) = self.parts() else {
            return;
        };
        entry.set_status(Status::Failed { error: reason });
        entry.conn().stop().await;
        manager.publish(McpEvent::StatusChanged {
            server: self.name.clone(),
        });
    }

    async fn changed(&self, kind: Kind) {
        let Some(manager) = self.manager.upgrade().map(|inner| McpManager { inner }) else {
            return;
        };
        let server = self.name.clone();
        manager.publish(match kind {
            Kind::Tools => McpEvent::ToolsChanged { server },
            Kind::Resources => McpEvent::ResourcesChanged { server },
            Kind::Prompts => McpEvent::PromptsChanged { server },
        });
    }
}

/// Connection callbacks run here (`callbacks`): once the Location is closing, in-flight callbacks are dropped and
/// later ones never start, so connections closing with the Location publish nothing. Clients re-fetch on MCP events,
/// which would boot the Location straight back up.
pub(super) struct Callbacks(pub(super) Weak<Inner>);

impl Runner for Callbacks {
    fn run(&self, work: BoxFuture<'static, ()>) {
        let closing = |inner: &Weak<Inner>| {
            inner
                .upgrade()
                .is_none_or(|inner| inner.closing.load(Ordering::SeqCst))
        };
        if closing(&self.0) {
            return;
        }
        let inner = self.0.clone();
        tokio::spawn(async move {
            if !closing(&inner) {
                work.await;
            }
        });
    }
}

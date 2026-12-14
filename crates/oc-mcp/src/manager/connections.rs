//! Lifecycle of attached client connections and manager shutdown.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use parking_lot::Mutex;

use crate::connection::{ConnectError, Connection};
use crate::link::Runner;
use crate::types::McpEvent;

use super::{
    AttachState, AttachedEntry, Attachment, Callbacks, Entry, FALLBACK_LIST_TIMEOUT, McpManager,
    attached_tools,
};

impl McpManager {
    /// Stops every server (Location disposal), publishing nothing. Servers stop in parallel, so one slow server's stop grace does not delay
    /// the rest past a service restart's kill deadline and leave them orphaned.
    pub async fn shutdown(&self) {
        self.inner
            .closing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let attached: Vec<Arc<AttachedEntry>> = self
            .inner
            .attached
            .lock()
            .drain(..)
            .flat_map(|(_, stack)| stack)
            .collect();
        futures::future::join_all(attached.iter().map(|entry| entry.connection.close())).await;
        for (_, stream) in self.inner.streams.lock().drain() {
            stream.abort();
        }
        for task in self.inner.scoped.lock().drain(..) {
            task.abort();
        }
        let entries: Vec<(String, Arc<Entry>)> = self
            .inner
            .entries
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        futures::future::join_all(entries.into_iter().map(|(name, entry)| async move {
            let _guard = self.inner.locks.lock(&name).await;
            entry.conn().stop().await;
        }))
        .await;
    }

    /// Attaches a client-hosted MCP server (`MCP.attach`): connects over `transport`, which the client already opened,
    /// with the legacy handshake, then lists its tools. Its tools are named after `name` like any server's. Attaching a
    /// name again stacks the new connection on top: it serves the name until it closes, then the most recent remaining
    /// connection takes over. A failed connect or tool list closes the transport.
    ///
    /// The handshake runs outside the lock, so a stalled client never blocks detach or fallback for its name; the lock
    /// only guards adding the finished connection to the stack.
    pub async fn attach(
        &self,
        name: &str,
        transport: Arc<dyn crate::transport::Transport>,
        events: tokio::sync::mpsc::UnboundedReceiver<crate::transport::TransportEvent>,
    ) -> Result<Attachment, ConnectError> {
        if self.closing() {
            transport.close().await;
            return Err(ConnectError::connect(name, "Connection closed"));
        }
        let options = &self.inner.options;
        let connection = Arc::new(
            Connection::attach(
                name,
                transport,
                events,
                &options.directory,
                options.elicitation.clone(),
                &options.client_info,
            )
            .await?,
        );
        // Set before the first tool list, so a connection closing meanwhile is never added to the stack; once added,
        // its close detaches it.
        let state = Arc::new(AttachState::default());
        {
            let (state, weak, name) =
                (state.clone(), Arc::downgrade(&self.inner), name.to_string());
            connection.on_close(move |_| {
                state.closed.store(true, Ordering::SeqCst);
                let Some(id) = *state.id.lock() else { return };
                let (name, inner) = (name.clone(), weak.clone());
                Callbacks(weak.clone()).run(Box::pin(async move {
                    if let Some(inner) = inner.upgrade() {
                        McpManager { inner }.detach_locked(&name, id).await;
                    }
                }));
            });
        }
        let listed = match connection.tools().await {
            Ok(listed) => listed,
            Err(error) => {
                connection.close().await;
                return Err(ConnectError::connect(name, error.to_string()));
            }
        };
        let _guard = self.inner.attached_locks.lock(name).await;
        if state.closed.load(Ordering::SeqCst) || self.closing() {
            connection.close().await;
            return Err(ConnectError::connect(name, "Connection closed"));
        }
        let id = self.inner.next_attached.fetch_add(1, Ordering::SeqCst);
        let entry = Arc::new(AttachedEntry {
            id,
            connection: connection.clone(),
            tools: Mutex::new(attached_tools(name, listed)),
        });
        self.inner
            .attached
            .lock()
            .entry(name.to_string())
            .or_default()
            .push(entry.clone());
        *state.id.lock() = Some(id);
        {
            let (weak, name, entry) = (
                Arc::downgrade(&self.inner),
                name.to_string(),
                Arc::downgrade(&entry),
            );
            connection.on_tools_changed(move || {
                let (weak_inner, name, entry) = (weak.clone(), name.clone(), entry.clone());
                Callbacks(weak.clone()).run(Box::pin(async move {
                    let (Some(inner), Some(entry)) = (weak_inner.upgrade(), entry.upgrade()) else {
                        return;
                    };
                    McpManager { inner }.refresh_attached(&name, &entry).await;
                }));
            });
        }
        let count = entry.tools.lock().len();
        tracing::info!(server = %name, tools = count, "mcp client attached");
        self.publish(McpEvent::ToolsChanged {
            server: name.to_string(),
        });
        Ok(Attachment {
            manager: Arc::downgrade(&self.inner),
            name: name.to_string(),
            id,
            done: false,
        })
    }

    /// Lists the tools of the top connection again after it reported a change. Bounded like fallback, so a connection
    /// that stalls after announcing a change cannot hold the lock; a failed list publishes nothing.
    async fn refresh_attached(&self, name: &str, entry: &Arc<AttachedEntry>) {
        let _guard = self.inner.attached_locks.lock(name).await;
        let top = self
            .inner
            .attached
            .lock()
            .get(name)
            .and_then(|stack| stack.last().cloned());
        if !top.is_some_and(|top| Arc::ptr_eq(&top, entry)) {
            return;
        }
        let Ok(Ok(listed)) =
            tokio::time::timeout(FALLBACK_LIST_TIMEOUT, entry.connection.tools()).await
        else {
            return;
        };
        *entry.tools.lock() = attached_tools(name, listed);
        self.publish(McpEvent::ToolsChanged {
            server: name.to_string(),
        });
    }

    pub(super) async fn detach_locked(&self, name: &str, id: u64) {
        let _guard = self.inner.attached_locks.lock(name).await;
        self.detach(name, id).await;
    }

    async fn detach(&self, name: &str, id: u64) {
        let (entry, top, next) = {
            let mut attached = self.inner.attached.lock();
            let Some(stack) = attached.get_mut(name) else {
                return;
            };
            let Some(position) = stack.iter().position(|e| e.id == id) else {
                return;
            };
            let top = position + 1 == stack.len();
            // Unlocked reads must never pick a closing connection, so update the stack before closing it.
            let entry = stack.remove(position);
            let next = stack.last().cloned();
            if next.is_none() {
                attached.shift_remove(name);
            }
            (entry, top, next)
        };
        entry.connection.close().await;
        let Some(next) = next else {
            self.publish(McpEvent::ToolsChanged {
                server: name.to_string(),
            });
            return;
        };
        // Closing an idle connection changes nothing visible.
        if !top {
            return;
        }
        // Idle connections ignore tool list changes, so the one taking over lists its tools again. A short timeout keeps
        // a half-open connection from holding the lock; it then keeps its stored tools.
        let previous = next.tools.lock().clone();
        if let Ok(Ok(listed)) =
            tokio::time::timeout(FALLBACK_LIST_TIMEOUT, next.connection.tools()).await
        {
            *next.tools.lock() = attached_tools(name, listed);
        }
        // Readers may have seen the stored tools in the meantime, so compare against both.
        let current = next.tools.lock().clone();
        if *entry.tools.lock() != current || previous != current {
            self.publish(McpEvent::ToolsChanged {
                server: name.to_string(),
            });
        }
    }
}

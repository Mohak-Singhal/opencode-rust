//! Server set reconciliation: applying a new server map, replacing changed servers, removing
//! missing ones and building entries.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use indexmap::IndexMap;

use crate::config::ServerConfig;
use crate::link::{AuthProvider, Link, LinkInput};
use crate::oauth;
use crate::oauth::fetch::Fetcher;
use crate::pool::{self, PoolInput, Selection};
use crate::types::{McpEvent, Status};

use super::McpManager;
use super::entry::{Callbacks, Conn, Entry, EntryEvents};

impl McpManager {
    /// Loads (or reloads after `config.updated`) the configured servers — the output of
    /// [`crate::config::merge_documents`] after policy filtering — and reconciles.
    ///
    /// The first call creates every entry as `pending`, marks disabled ones and starts the rest
    /// in the background. Later calls replace servers whose config changed (deep equality),
    /// remove missing ones and leave unchanged ones alone.
    pub async fn set_servers(&self, servers: IndexMap<String, ServerConfig>) {
        *self.inner.base.lock() = servers;
        self.reconcile().await;
    }

    pub(super) async fn reconcile(&self) {
        let _permit = self.inner.reconcile_lock.lock().await;
        let servers = self.effective();
        let initial = self.inner.applied.lock().is_none() && self.inner.entries.lock().is_empty();
        if initial {
            let started = tokio::time::Instant::now();
            let entries: Vec<(String, Arc<Entry>)> = servers
                .iter()
                .map(|(name, config)| {
                    (name.clone(), self.make_entry(name, config.clone(), started))
                })
                .collect();
            {
                let mut map = self.inner.entries.lock();
                for (name, entry) in &entries {
                    map.insert(name.clone(), entry.clone());
                }
            }
            *self.inner.applied.lock() = Some(servers);
            // Initial connections stay asynchronous so one slow server does not block startup.
            let mut starting = Vec::new();
            for (name, entry) in entries {
                if entry.config.disabled() {
                    entry.set_status(Status::Disabled);
                    entry.open_startup();
                    self.publish(McpEvent::StatusChanged { server: name });
                    continue;
                }
                starting.push((name, entry));
            }
            // Upstream forks each startup, and the forked fibers announce `pending` before the State
            // notification that started them returns; announcing here keeps that order.
            for (name, entry) in &starting {
                entry.set_status(Status::Pending);
                entry.announced.store(true, Ordering::SeqCst);
                self.publish(McpEvent::StatusChanged {
                    server: name.clone(),
                });
            }
            for (name, entry) in starting {
                let this = self.clone();
                tokio::spawn(async move {
                    let _guard = this.inner.locks.lock(&name).await;
                    // connect() or disconnect() may have settled the server while this startup waited to run.
                    if entry.status() != Status::Pending {
                        entry.announced.store(false, Ordering::SeqCst);
                        entry.open_startup();
                        return;
                    }
                    entry.conn().start().await;
                });
            }
            return;
        }
        let previous = self.inner.applied.lock().clone().unwrap_or_default();
        let mut names: Vec<String> = previous.keys().cloned().collect();
        for name in servers.keys() {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        for name in names {
            let before = previous.get(&name);
            let after = servers.get(&name);
            if before == after {
                continue;
            }
            let _guard = self.inner.locks.lock(&name).await;
            match after {
                None => self.remove_server(&name).await,
                Some(config) => self.replace_server(&name, config.clone()).await,
            }
        }
        *self.inner.applied.lock() = Some(servers);
    }

    async fn replace_server(&self, name: &str, config: ServerConfig) {
        if let Some(previous) = self.entry(name) {
            previous.conn().stop().await;
        }
        let entry = self.make_entry(name, config, tokio::time::Instant::now());
        self.inner
            .entries
            .lock()
            .insert(name.to_string(), entry.clone());
        if entry.config.disabled() {
            entry.set_status(Status::Disabled);
            self.publish(McpEvent::StatusChanged {
                server: name.to_string(),
            });
        } else {
            entry.conn().start().await;
        }
        entry.open_startup();
    }

    async fn remove_server(&self, name: &str) {
        let Some(entry) = self.entry(name) else {
            return;
        };
        entry.conn().stop().await;
        // Credentials are keyed by name + URL and intentionally survive removal.
        self.inner.entries.lock().shift_remove(name);
        self.publish(McpEvent::StatusChanged {
            server: name.to_string(),
        });
    }

    /// `makeEntry`: the server's entry with its connection, pooled when its config asks for that.
    fn make_entry(
        &self,
        name: &str,
        config: ServerConfig,
        started: tokio::time::Instant,
    ) -> Arc<Entry> {
        let entry = Entry::new(name, config, started);
        let options = &self.inner.options;
        let weak_entry = Arc::downgrade(&entry);
        let credentials = options.credentials.clone();
        // The credential one start connects with: the integration's latest, or none. Read it once per start and pass
        // the result along, so anything keyed on it and the provider it builds agree on the account.
        let select_credential = {
            let (weak, credentials) = (weak_entry.clone(), credentials.clone());
            move || {
                let (weak, credentials) = (weak.clone(), credentials.clone());
                async move {
                    let Some(entry) = weak.upgrade() else {
                        return Ok(None);
                    };
                    let (ServerConfig::Remote(_), Some(integration_id), Some(store)) =
                        (&entry.config, &entry.integration_id, &credentials)
                    else {
                        return Ok(None);
                    };
                    store
                        .list(integration_id)
                        .await
                        .map(|mut rows| rows.pop())
                        .map_err(|e| e.to_string())
                }
            }
        };
        let provider = {
            let (weak, credentials, server, identity_tokens) = (
                weak_entry.clone(),
                credentials.clone(),
                name.to_string(),
                options.identity_tokens.clone(),
            );
            move |credential: Option<crate::oauth::StoredCredential>| -> Option<Arc<crate::oauth::ConnectAuth>> {
                let entry = weak.upgrade()?;
                let (ServerConfig::Remote(remote), Some(_)) = (&entry.config, &entry.integration_id) else { return None };
                Some(Arc::new(oauth::connect_provider_with_identity(
                    remote,
                    credential,
                    credentials.as_ref(),
                    Fetcher::new(server.clone())
                        .with_same_origin_base_headers(&remote.url, remote.headers.clone()),
                    identity_tokens.clone(),
                    server.clone(),
                )))
            }
        };
        let auth_provider: AuthProvider = {
            let (select_credential, provider) = (select_credential.clone(), provider.clone());
            Arc::new(move || {
                let (select_credential, provider) = (select_credential.clone(), provider.clone());
                Box::pin(async move { Ok(provider(select_credential().await?)) })
            })
        };
        let link = LinkInput {
            name: name.to_string(),
            // Pooling offers 2026-07-28, the only revision a connection can be shared on.
            config: pool::effective_config(&entry.config),
            directory: options.directory.clone(),
            shared: false,
            client_info: options.client_info.clone(),
            mcp_events: options.mcp_events,
            mcp_skills: options.mcp_skills,
            auth_provider,
            elicitation: options.elicitation.clone(),
            lock: self.inner.locks.get(name),
            callbacks: Arc::new(Callbacks(Arc::downgrade(&self.inner))),
            fork: Arc::new(Callbacks(Arc::downgrade(&self.inner))),
            events: Arc::new(EntryEvents {
                manager: Arc::downgrade(&self.inner),
                name: name.to_string(),
                entry: weak_entry,
            }),
        };
        // A server that uses an identity is never shared: the same identity
        // name can stand for another account elsewhere (2.5.1).
        let uses_identity = options.identity_tokens.is_some()
            && matches!(&entry.config, ServerConfig::Remote(r) if r.identity.is_some());
        let conn = match options
            .pool
            .clone()
            .filter(|_| pool::pooled(&entry.config) && !uses_identity)
        {
            None => Conn::Direct(Link::new(link)),
            Some(pool) => {
                let config = link.config.clone();
                let (directory, client_info, mcp_events, mcp_skills) = (
                    options.directory.clone(),
                    options.client_info.clone(),
                    options.mcp_events,
                    options.mcp_skills,
                );
                let select: pool::Select = Arc::new(move || {
                    let (config, directory, client_info) =
                        (config.clone(), directory.clone(), client_info.clone());
                    let (select_credential, provider) =
                        (select_credential.clone(), provider.clone());
                    Box::pin(async move {
                        if let ServerConfig::Local(local) = &config {
                            // Resolved exactly as the spawn resolves it, `~` included, so the key matches where the
                            // server runs.
                            let cwd =
                                crate::connection::resolve_cwd(&directory, local.cwd.as_deref());
                            let key = pool::key(&pool::KeyInput {
                                config: &config,
                                cwd: Some(&cwd),
                                credential: None,
                                client_info: Some(&client_info),
                                mcp_events,
                                mcp_skills,
                            });
                            return Selection {
                                key,
                                auth_provider: crate::link::no_auth(),
                            };
                        }
                        let credential = select_credential().await;
                        let id = credential
                            .as_ref()
                            .ok()
                            .and_then(|c| c.as_ref().map(|c| c.id.clone()));
                        let key = pool::key(&pool::KeyInput {
                            config: &config,
                            cwd: None,
                            credential: id.as_deref(),
                            client_info: Some(&client_info),
                            mcp_events,
                            mcp_skills,
                        });
                        let auth_provider: AuthProvider = Arc::new(move || {
                            let result = credential.clone().map(&provider);
                            Box::pin(async move { result })
                        });
                        Selection { key, auth_provider }
                    })
                });
                Conn::Pooled(pool.connection(PoolInput { link, select }))
            }
        };
        let _ = entry.conn.set(conn);
        entry
    }
}

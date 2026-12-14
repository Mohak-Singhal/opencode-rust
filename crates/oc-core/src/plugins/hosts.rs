//! The plugin host lifecycle: creating the sidecar host, its event listeners, announcements, and file-watch rebuilds.

use std::path::PathBuf;
use std::sync::Arc;

use oc_plugin::{HostEvent, HostOptions, LocationRef, PluginApi, PluginHost};
use serde_json::Value;
use tokio::sync::broadcast;

use super::{DomainChange, Notice, Plugins, domain_event};
use crate::location::Location;
use crate::plugins::api::CoreApi;

impl Plugins {
    pub fn subscribe_changes(&self) -> broadcast::Receiver<DomainChange> {
        self.changes.subscribe()
    }

    /// The plugin host, when one was created.
    pub fn host(&self) -> Option<&PluginHost> {
        self.host.get()
    }

    pub(super) fn me(&self) -> Arc<Plugins> {
        self.me.upgrade().expect("plugins alive")
    }

    pub(crate) fn host_or_create(&self) -> &PluginHost {
        self.host.get_or_init(|| {
            let api =
                self.api.read().clone().unwrap_or_else(|| {
                    Arc::new(CoreApi::new(self.me.clone())) as Arc<dyn PluginApi>
                });
            let host = PluginHost::new(
                HostOptions::from_global(&self.global, self.app_info.clone()),
                api,
            );
            self.spawn_listeners(&host);
            host
        })
    }

    pub(super) fn spawn_listeners(&self, host: &PluginHost) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // Host notifications.
        let mut rx = host.subscribe();
        let weak = self.me.clone();
        handle.spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let Some(plugins) = weak.upgrade() else { break };
                        plugins.host_event(event).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
        // `ctx.event.subscribe()`: forward every bus event while some plugin listens.
        let mut events = self.bus.subscribe();
        let weak = self.me.clone();
        handle.spawn(async move {
            loop {
                match events.recv().await {
                    Ok(env) => {
                        let Some(plugins) = weak.upgrade() else { break };
                        let Some(host) = plugins.host.get() else {
                            continue;
                        };
                        if !host.wants_events() {
                            continue;
                        }
                        let location = plugins.bus.route(&env).map(|l| LocationRef {
                            directory: l.directory,
                            workspace_id: l.workspace_id,
                        });
                        let wire = serde_json::to_value(&*env).unwrap_or(Value::Null);
                        host.publish_event(location.as_ref(), &wire);
                        // `session.moved` routes to the session's old and new Locations (core/src/bus.ts `prepareRoutes`).
                        if env.kind == "session.moved"
                            && let Ok(target) =
                                serde_json::from_value::<LocationRef>(env.data["location"].clone())
                            && location.as_ref().is_none_or(|l| {
                                l.directory != target.directory
                                    || l.workspace_id != target.workspace_id
                            })
                        {
                            host.publish_event(Some(&target), &wire);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
    }

    pub(super) async fn host_event(&self, event: HostEvent) {
        match event {
            HostEvent::Watch { file } => self.watch_file(file),
            // An activation announces its own changes once it finished (`Plugins::activate`).
            HostEvent::PluginsChanged {
                activation: true, ..
            } => {}
            HostEvent::PluginsChanged {
                location,
                activation: false,
            } => self.announce(&location.key()),
            HostEvent::DomainsChanged {
                location,
                domains,
                activation,
            } => {
                let key = location.key();
                let settled = self
                    .locations
                    .lock()
                    .get(&key)
                    .is_some_and(|s| s.announced.is_some());
                for domain in domains {
                    self.cache.lock().remove(&(key.clone(), domain.clone()));
                    self.catalog_changed(&domain);
                    if settled && !activation {
                        self.notify_domain(
                            &key,
                            &domain,
                            Some(oc_schema::types::LocationRef {
                                directory: key.clone(),
                                workspace_id: None,
                            }),
                        );
                    }
                    if domain == "websearch" && settled {
                        self.search_providers(&key).await;
                    }
                    let _ = self.changes.send(DomainChange {
                        key: key.clone(),
                        domain,
                    });
                }
            }
            HostEvent::Restarted => {
                self.cache.lock().clear();
                self.catalog_changed("*");
                let keys: Vec<String> = self.locations.lock().keys().cloned().collect();
                for key in keys {
                    for domain in [
                        "agent",
                        "command",
                        "skill",
                        "tool",
                        "mcp",
                        "reference",
                        "model",
                        "provider",
                        "integration",
                        "websearch",
                        "vcs",
                        "worktree",
                    ] {
                        let _ = self.changes.send(DomainChange {
                            key: key.clone(),
                            domain: domain.into(),
                        });
                    }
                }
            }
            HostEvent::Crashed { status } => tracing::warn!(%status, "plugin host crashed"),
            HostEvent::HooksChanged { .. } | HostEvent::RpcChanged { .. } => {}
        }
    }

    /// Publishes `plugin.updated` when the inventory differs from the last announced one (only once
    /// the location's first activation settled; the boot notifications announce that one).
    pub(super) fn announce(&self, key: &str) {
        let inventory = self.inventory(key);
        let previous = {
            let mut locations = self.locations.lock();
            let Some(state) = locations.get_mut(key) else {
                return;
            };
            match &state.announced {
                Some(previous) if *previous != inventory => {
                    state.announced.replace(inventory.clone())
                }
                _ => None,
            }
        };
        let Some(previous) = previous else { return };
        let at = Some(oc_schema::types::LocationRef {
            directory: key.to_string(),
            workspace_id: None,
        });
        // A plugin disabled after a failing transform: its registrations are refreshed, including
        // the domain whose rebuild failed (`State.group` refresh), before the inventory update.
        let failed = |list: &[Value], id: &str| {
            list.iter()
                .any(|p| p["id"] == id && p["state"]["status"] == "failed")
        };
        for plugin in &inventory {
            let Some(id) = plugin.get("id").and_then(Value::as_str) else {
                continue;
            };
            if failed(&previous, id) {
                continue;
            }
            let Some(error) = plugin.pointer("/state/error").and_then(Value::as_str) else {
                continue;
            };
            let Some(domain) = error
                .strip_prefix("Plugin disabled after ")
                .and_then(|r| r.split_once(".transform failed"))
                .map(|(d, _)| d)
            else {
                continue;
            };
            self.cache
                .lock()
                .remove(&(key.to_string(), domain.to_string()));
            self.catalog_changed(domain);
            // The failed domain is compared with what it last announced. With nothing recorded since the
            // location booted, that is the boot burst (or the rebuild that failed), which upstream computes
            // after the failure disabled the plugin (`State.get` rebuilds without the failed group before its
            // notify reads the value): unchanged, so `State.changes` publishes nothing.
            if domain_event(domain).is_some()
                && (Self::gated(domain).is_none() || self.has_projection(key, domain))
            {
                self.notify_domain(key, domain, at.clone());
            }
            let _ = self.changes.send(DomainChange {
                key: key.to_string(),
                domain: domain.to_string(),
            });
        }
        self.notice(key, Notice::Inventory { at });
    }

    /// Rebuilds every domain plugins transform at the location, like the domain States' notify at
    /// the end of an activation batch (a failing transform disables its plugin right away).
    pub async fn rebuild(&self, location: &Arc<Location>) {
        let Some(host) = self.host.get() else { return };
        let domains = host.transform_domains(&LocationRef::new(location.key.clone()));
        let version = self.app_info["version"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        for domain in domains {
            match domain.as_str() {
                "agent" => {
                    self.agents(location, &self.global.home).await;
                }
                "skill" => {
                    self.skills(location, &self.global, &version).await;
                }
                "reference" => {
                    self.references(location, &self.global).await;
                }
                "mcp" => {
                    let sections = crate::mcp::sections(location);
                    self.mcp_servers(location, oc_mcp::config::merge_documents(sections.iter()))
                        .await;
                }
                "command" => {
                    self.commands(&location.key, vec![]).await;
                }
                "tool" => {
                    self.tool_list(&location.key).await;
                }
                "websearch" => self.search_providers(&location.key).await,
                _ => {}
            }
        }
    }

    pub(super) fn watch_file(&self, file: PathBuf) {
        if oc_config::discovery::filewatcher_disabled() || !self.watched.lock().insert(file.clone())
        {
            return;
        }
        let mut watcher = self.watcher.lock();
        if watcher.is_none() {
            let weak = self.me.clone();
            let Ok(handle) = tokio::runtime::Handle::try_current() else {
                return;
            };
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
            let created =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    let Ok(event) = event else { return };
                    if matches!(event.kind, notify::EventKind::Access(_)) {
                        return;
                    }
                    for path in event.paths {
                        let _ = tx.send(path);
                    }
                });
            match created {
                Ok(w) => *watcher = Some(w),
                Err(error) => {
                    tracing::warn!(%error, "plugin file watcher unavailable");
                    return;
                }
            }
            handle.spawn(async move {
                while let Some(first) = rx.recv().await {
                    let mut changed = vec![first];
                    // Debounce like upstream's supervisor (100 ms).
                    let deadline =
                        tokio::time::Instant::now() + std::time::Duration::from_millis(100);
                    while let Ok(Some(path)) = tokio::time::timeout_at(deadline, rx.recv()).await {
                        changed.push(path);
                    }
                    let Some(plugins) = weak.upgrade() else { break };
                    plugins.files_changed(&changed).await;
                }
            });
        }
        if let Some(w) = watcher.as_mut() {
            use notify::Watcher;
            if let Err(error) = w.watch(&file, notify::RecursiveMode::NonRecursive) {
                tracing::debug!(%error, file = %file.display(), "cannot watch plugin file");
            }
        }
    }

    pub(super) async fn files_changed(&self, files: &[PathBuf]) {
        let targets: Vec<Arc<Location>> = {
            let watched = self.watched.lock();
            let locations = self.locations.lock();
            locations
                .values()
                .filter(|s| {
                    files.iter().any(|f| {
                        watched.contains(f) && s.locals.iter().any(|l| f.starts_with(l) || f == l)
                    }) || files
                        .iter()
                        .any(|f| s.locals.iter().any(|l| f.starts_with(l)))
                })
                .filter_map(|s| s.location.clone())
                .collect()
        };
        for location in targets {
            tracing::info!(location = %location.key, "plugin source changed; reloading plugins");
            self.load(location, true).await;
        }
    }
}

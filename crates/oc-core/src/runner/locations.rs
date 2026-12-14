//! Per-location state: loading, watching, reloading, and closing locations, plus their MCP managers and snapshotters.

use std::path::PathBuf;
use std::sync::Arc;

use super::{Engine, Loaded};
use crate::location::Location;
use crate::runner::check::GitSnapshots;
use crate::step;

impl Engine {
    pub async fn location(&self, directory: &str) -> anyhow::Result<Arc<Location>> {
        // Equivalent placements (`/p/`, `/p//`) share one location (`LocationServiceMap.canonical`).
        let directory = &crate::location::canonical_directory(directory);
        if let Some(l) = self.locations.lock().get(directory).cloned() {
            return Ok(l);
        }
        // `FileSystem.node` refuses to build a Location for a directory that is gone (a session whose folder was
        // deleted still admits input since 2.2.7, and its execution then fails with this).
        if !std::path::Path::new(directory).is_dir() {
            // `LocationLifecycle` still builds alongside it and records the project's activity: the Location
            // resolves the project without persisting it, and an existing row is touched and announced.
            let project = crate::project::resolve(std::path::Path::new(directory)).await;
            let at = oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            };
            crate::project::activate(
                &self.app.bus,
                &self.app.project_activity,
                &project.id,
                Some(at),
            );
            anyhow::bail!("Directory not found: {directory}");
        }
        // The OpenCode Console plugin loads the workspace config before the location's config is first read.
        self.console_refresh(directory).await;
        let loc = Arc::new(
            Location::load_with(
                &self.app.global,
                &self.app.bus,
                std::path::Path::new(directory),
                self.app.wellknown.get().cloned(),
            )
            .await?,
        );
        loc.fetch_instructions(None).await;
        crate::reference::refresh(&self.app, crate::reference::list(&loc, &self.app.global));
        let (loc, inserted) = {
            let mut locations = self.locations.lock();
            // A concurrent load may have won; keep one location per key.
            match locations.get(directory) {
                Some(existing) => (existing.clone(), false),
                None => {
                    locations.insert(directory.to_string(), loc.clone());
                    (loc, true)
                }
            }
        };
        self.app.plugins.ensure(&loc);
        self.sync_home_memory(directory, &loc);
        // The goal plugin's activation pauses goals an earlier process left active.
        if inserted
            && self
                .app
                .plugins
                .builtin_enabled(&loc.key, crate::goal::PLUGIN_ID)
        {
            self.goal_scan();
        }
        self.watch(directory, &loc);
        self.console_watch(directory);
        self.console_skills(directory);
        // Part of the location's boot: its burst announces the artifact providers.
        self.console_features(directory, false).await;
        Ok(loc)
    }

    /// Start/stop the scoped `opencode.home-memory` task as activation/config changes.
    pub(super) fn sync_home_memory(&self, directory: &str, location: &Arc<Location>) {
        let active = self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::home_memory::PLUGIN_ID)
            && crate::home_memory::layout(location, &self.app.global).is_some();
        let mut tasks = self.home_memories.lock();
        if !active {
            if let Some(task) = tasks.remove(directory) {
                task.abort();
            }
            return;
        }
        if tasks.contains_key(directory) {
            return;
        }
        if let Some(layout) = crate::home_memory::layout(location, &self.app.global)
            && let Err(error) = crate::home_memory::ensure(&layout)
        {
            tracing::warn!(%error, "failed to create home memory folders");
        }
        let app = self.app.clone();
        let location = location.clone();
        tasks.insert(
            directory.to_string(),
            tokio::spawn(crate::home_memory::run(app, location)),
        );
    }

    /// Watch the location's config sources; changes (debounced) reload it.
    pub(super) fn watch(&self, directory: &str, location: &Location) {
        if oc_config::discovery::filewatcher_disabled()
            || self.watches.lock().contains_key(directory)
        {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut watch = match crate::config_watch::ConfigWatch::new(tx) {
            Ok(w) => w,
            Err(error) => {
                tracing::warn!(error = %error, "config watcher unavailable");
                return;
            }
        };
        watch.reconcile(location.sources.watch_plan(), location.inputs.clone());
        let me = self.me.clone();
        let key = directory.to_string();
        let handle = tokio::spawn(async move {
            while crate::config_watch::debounced(&mut rx).await.is_some() {
                let Some(engine) = me.upgrade() else { break };
                match engine.reload_location(&key).await {
                    Ok(location) => {
                        watch.reconcile(location.sources.watch_plan(), location.inputs.clone())
                    }
                    Err(error) => {
                        tracing::error!(directory = %key, error = %error, "failed to reload config")
                    }
                }
            }
        });
        self.watches.lock().insert(directory.to_string(), handle);
    }

    /// A location scope closed (`location.shutdown`): reject its pending permissions, cancel its forms (including
    /// MCP elicitations of its servers), shut its MCP servers down and drop the cached location.
    pub async fn close_location(&self, directory: &str) {
        let directory = crate::location::canonical_directory(directory);
        let directory = directory.as_str();
        let location = self.locations.lock().remove(directory);
        // Mark it closed before rejecting its interactions, so a step whose permission ask or question is
        // cancelled here sees the shutdown (and continues on a fresh load) rather than a user decline.
        if let Some(l) = &location {
            l.mark_closed();
        }
        if let Some(handle) = self.watches.lock().remove(directory) {
            handle.abort();
        }
        if let Some(handle) = self.consoles.lock().remove(directory) {
            handle.abort();
        }
        if let Some(handle) = self.home_memories.lock().remove(directory) {
            handle.abort();
        }
        // `instance.ts` scope close: evict warm REPL entries tagged with this location.
        if let Some(repl) = &self.app.sessions.repl {
            repl.forget_location(directory);
        }
        crate::console_config::forget(directory);
        crate::console_artifacts::sync(directory, None);
        crate::console_watches::sync(
            directory,
            None,
            crate::console_watches::AppHost::new(&self.app, String::new()),
        );
        let canonical = location
            .as_ref()
            .map(|l| l.directory.display().to_string())
            .unwrap_or_else(|| directory.to_string());
        let in_location = |session: &str| {
            self.app.sessions.get(session).is_ok_and(|s| {
                let at = crate::location::canonical_directory(&s.location.directory);
                at == directory || s.location.directory == canonical
            })
        };
        self.app.permissions.reject_where(in_location);
        self.app.forms.cancel_where(in_location);
        self.cancel_precomputed(in_location);
        self.app.model_transport.close_where(in_location);
        let mcp = self.mcps.lock().await.remove(&canonical);
        if let Some(mcp) = mcp {
            mcp.shutdown().await;
        }
        self.app.plugins.close(directory).await;
        self.models.close_location(directory);
    }

    /// `Config.reload()`: re-run discovery and load; when the entries or compatibility roots changed, replace the
    /// cached location, reconfigure its MCP servers and publish `config.updated`.
    /// Keys of the loaded locations.
    pub fn loaded_locations(&self) -> Vec<String> {
        self.locations.lock().keys().cloned().collect()
    }

    pub async fn reload_location(&self, directory: &str) -> anyhow::Result<Arc<Location>> {
        let previous = self.locations.lock().get(directory).cloned();
        let next = Location::load_with(
            &self.app.global,
            &self.app.bus,
            std::path::Path::new(directory),
            self.app.wellknown.get().cloned(),
        )
        .await?;
        if let Some(previous) = &previous
            && previous.entries == next.entries
            && previous.sources.compatibility() == next.sources.compatibility()
        {
            return Ok(previous.clone());
        }
        let next = Arc::new(next);
        // Configured instruction URLs are fetched again on every config update.
        next.fetch_instructions(previous.as_deref()).await;
        crate::reference::refresh(&self.app, crate::reference::list(&next, &self.app.global));
        self.locations
            .lock()
            .insert(directory.to_string(), next.clone());
        self.app.plugins.ensure_reload(&next);
        self.sync_home_memory(directory, &next);
        let key = next.directory.display().to_string();
        let mcp = self.mcps.lock().await.get(&key).cloned();
        if let Some(mcp) = mcp {
            mcp.set_servers(crate::mcp::servers(&self.app.plugins, &next).await)
                .await;
        }
        self.app.bus.publish(
            "config.updated",
            serde_json::json!({}),
            Some(oc_schema::types::LocationRef {
                directory: directory.to_string(),
                workspace_id: None,
            }),
        );
        Ok(next)
    }

    /// The MCP manager for a location (started lazily, events forwarded to the bus).
    pub async fn mcp(&self, location: &Location) -> Arc<oc_mcp::manager::McpManager> {
        let key = location.directory.display().to_string();
        let mut mcps = self.mcps.lock().await;
        if let Some(m) = mcps.get(&key) {
            return m.clone();
        }
        // The manager publishes on the bus as it goes, like upstream's MCP service, so its startup
        // statuses come before what the location boot publishes next.
        let bus = self.app.bus.clone();
        let loc = oc_schema::types::LocationRef {
            directory: key.clone(),
            workspace_id: None,
        };
        let sink: oc_mcp::manager::EventSink = Arc::new(move |ev: &oc_mcp::types::McpEvent| {
            bus.publish(ev.event_type(), ev.payload(), Some(loc.clone()));
        });
        let m = crate::mcp::manager(
            self.models.credential_store(),
            self.app.global.locks(),
            &self.app.forms,
            location,
            &self.app.version,
            &self.app.plugins,
            &self.app.mcp_pool,
            sink,
        )
        .await;
        // `Credential.Event.Switched` for a server's integration (an OAuth login through the
        // integration API) brings that server back online with the new credential.
        let mut events = self.app.bus.subscribe();
        let manager = Arc::downgrade(&m);
        tokio::spawn(async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };
                if event.kind != "credential.switched" {
                    continue;
                }
                let Some(id) = event
                    .data
                    .get("integrationID")
                    .and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                let Some(manager) = manager.upgrade() else {
                    return;
                };
                if manager
                    .servers()
                    .iter()
                    .any(|s| s.integration_id.as_deref() == Some(id))
                {
                    manager.credential_switched(id).await;
                }
            }
        });
        mcps.insert(key, m.clone());
        m
    }

    /// Git snapshots for a session location (`Snapshot` service), honoring `snapshots: false`.
    pub fn snapshotter(&self, loaded: &Loaded) -> Option<Arc<dyn step::Snapshotter>> {
        if oc_config::fold::snapshots(&loaded.sel.location.entries) == Some(false) {
            return None;
        }
        let project = &loaded.sel.location.project;
        if !matches!(project.vcs, Some(crate::project::Vcs::Git { .. })) {
            return None;
        }
        let dir = loaded.sel.session.location.directory.clone();
        let snaps = self
            .snapshots
            .lock()
            .entry(dir.clone())
            .or_insert_with(|| {
                Arc::new(oc_git::Snapshots::new(
                    oc_git::Git::new(),
                    oc_git::snapshot::SnapshotLocation {
                        data: self.app.global.data.clone(),
                        project_id: project.id.clone(),
                        project_directory: project.directory.clone(),
                        directory: PathBuf::from(&dir),
                        vcs: Some("git".into()),
                    },
                ))
            })
            .clone();
        Some(Arc::new(GitSnapshots(snaps)))
    }

    pub fn invalidate_locations(&self) {
        self.locations.lock().clear();
    }
}

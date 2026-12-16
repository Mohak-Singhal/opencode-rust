//! Sidecar lifecycle: lazy start, crash restart with backoff and load replay, module loading and
//! the periodic plugin auto-update loop.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::process::{Incoming, Sidecar};
/// A borrowed [`crate::host::BlockedFn`] (`(target, spec)`).
pub(crate) type BlockedFnRef = dyn Fn(&str, &str) -> bool + Send + Sync;

use crate::protocol::{Activation, LocationRef, ModuleLoad, Operation, PROTOCOL_VERSION};
use crate::supervisor::{self, LoadOutcome, Loaded};

use super::{
    HOST_JS, Handler, HostEvent, Inner, LoadRequest, LoadResult, LocationState,
    PLUGIN_UPDATE_INTERVAL, mutable_plugin_target,
};

impl Inner {
    pub(super) async fn auto_update_loop(inner: Weak<Self>) {
        periodic_update_loop(PLUGIN_UPDATE_INTERVAL, move || {
            let inner = inner.clone();
            async move {
                let Some(inner) = inner.upgrade() else {
                    return false;
                };
                if inner.stopping.load(Ordering::SeqCst) {
                    return false;
                }
                inner.auto_update_tick().await;
                true
            }
        })
        .await;
    }

    /// Check and update mutable package targets in the last request for every loaded location.
    async fn auto_update_tick(self: &Arc<Self>) {
        let requests: Vec<LoadRequest> = self
            .locations
            .lock()
            .values()
            .filter_map(|state| state.request.clone())
            .collect();
        let mut targets: HashMap<String, Vec<LoadRequest>> = HashMap::new();
        for request in requests {
            let mut seen = HashSet::new();
            for operation in &request.operations {
                let Operation::Add { target, .. } = operation else {
                    continue;
                };
                if mutable_plugin_target(target) && seen.insert(target.clone()) {
                    targets
                        .entry(target.clone())
                        .or_default()
                        .push(request.clone());
                }
            }
        }
        if targets.is_empty() {
            return;
        }
        let bun = match self.bun.resolve().await {
            Ok(bun) => bun,
            Err(error) => {
                tracing::warn!(%error, "failed to resolve Bun for plugin update check");
                return;
            }
        };
        for (target, requests) in targets {
            match self.npm.check(&bun, &target).await {
                Ok(true) => match self.npm.update(&bun, &target).await {
                    Ok(_) => {
                        for request in requests {
                            if let Some(current) = self
                                .with(&request.location, |state| state.request.clone())
                                .flatten()
                            {
                                self.clone().load(current).await;
                            }
                        }
                    }
                    Err(error) => tracing::warn!(%error, %target, "failed to auto-update plugin"),
                },
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, %target, "failed to check plugin update"),
            }
        }
    }

    pub(super) fn current(&self) -> Option<Arc<Sidecar>> {
        self.sidecar.lock().clone().filter(|s| s.is_alive())
    }

    pub(super) fn with<T>(
        &self,
        location: &LocationRef,
        f: impl FnOnce(&LocationState) -> T,
    ) -> Option<T> {
        self.locations.lock().get(&location.key()).map(f)
    }

    pub(super) fn reference(&self, key: &str) -> Option<LocationRef> {
        self.locations
            .lock()
            .get(key)
            .and_then(|s| s.reference.clone())
    }

    pub(super) fn emit(&self, event: HostEvent) {
        let _ = self.events.send(event);
    }

    fn host_script(&self) -> Result<PathBuf, String> {
        if let Some(path) = std::env::var_os("OPENCODE_RS_PLUGIN_HOST_JS").filter(|v| !v.is_empty())
        {
            return Ok(PathBuf::from(path));
        }
        let digest = crate::bun::sha256_hex(HOST_JS.as_bytes());
        let directory = self
            .options
            .bin
            .join("opencode-rs-plugin-host")
            .join(&digest[..16]);
        let path = directory.join("host.js");
        if std::fs::read(&path).is_ok_and(|bytes| crate::bun::sha256_hex(&bytes) == digest) {
            return Ok(path);
        }
        crate::bun::install_bytes(&directory, &path, HOST_JS.as_bytes())?;
        Ok(path)
    }

    pub(super) async fn ensure(self: &Arc<Self>) -> Result<Arc<Sidecar>, String> {
        if let Some(sidecar) = self.current() {
            return Ok(sidecar);
        }
        let _guard = self.start.lock().await;
        if let Some(sidecar) = self.current() {
            return Ok(sidecar);
        }
        if self.stopping.load(Ordering::SeqCst) {
            return Err("plugin host is shutting down".into());
        }
        let bun = self.bun.resolve().await?;
        let script = self.host_script()?;
        let incoming: Arc<dyn Incoming> = Arc::new(Handler {
            inner: Arc::downgrade(self),
        });
        tokio::fs::create_dir_all(&self.options.cwd).await.ok();
        let sidecar = Sidecar::spawn(&bun, &script, &self.options.cwd, incoming)
            .map_err(|e| format!("Failed to start plugin host ({}): {e}", bun.display()))?;
        let init = sidecar
            .request(
                "initialize",
                json!({ "app": self.options.app, "protocol": PROTOCOL_VERSION }),
            )
            .await
            .map_err(|e| format!("Plugin host failed to initialize: {e}"))?;
        let protocol = init.get("protocol").and_then(Value::as_u64).unwrap_or(0);
        if protocol != PROTOCOL_VERSION {
            sidecar.kill();
            return Err(format!(
                "Plugin host protocol mismatch: expected {PROTOCOL_VERSION}, got {protocol}"
            ));
        }
        let version = init
            .get("bun")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string();
        tracing::info!(pid = ?sidecar.pid, bun = %version, "plugin host started");
        for state in self.locations.lock().values_mut() {
            state.in_sidecar = false;
            state.running.clear();
        }
        *self.sidecar.lock() = Some(sidecar.clone());
        let supervisor = Arc::downgrade(self);
        let watched = sidecar.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let status = watched.wait().await;
            let Some(inner) = supervisor.upgrade() else {
                return;
            };
            inner.exited(watched, status, started.elapsed()).await;
        });
        Ok(sidecar)
    }

    // Boxed: `ensure` spawns a task that calls this, which calls `ensure` again.
    fn exited(
        self: Arc<Self>,
        sidecar: Arc<Sidecar>,
        status: String,
        lived: Duration,
    ) -> futures::future::BoxFuture<'static, ()> {
        Box::pin(async move {
            {
                let mut current = self.sidecar.lock();
                if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &sidecar)) {
                    *current = None;
                }
            }
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            tracing::error!(%status, "plugin host exited unexpectedly");
            self.emit(HostEvent::Crashed { status });
            let requests: Vec<LoadRequest> = {
                let mut locations = self.locations.lock();
                for state in locations.values_mut() {
                    state.in_sidecar = false;
                    state.running.clear();
                    state.hooks.clear();
                    state.rpc.clear();
                    state.interest = 0;
                    for domain in state.domains.drain() {
                        *state.revisions.entry(domain).or_default() += 1;
                    }
                }
                locations
                    .values()
                    .filter_map(|s| s.request.clone())
                    .collect()
            };
            if requests.is_empty() {
                return;
            }
            let attempt = {
                let mut attempts = self.attempts.lock();
                if lived > Duration::from_secs(60) {
                    *attempts = 0;
                }
                *attempts += 1;
                *attempts
            };
            let delay = Duration::from_secs((1u64 << (attempt - 1).min(5)).min(30));
            tracing::info!(?delay, attempt, "restarting plugin host");
            tokio::time::sleep(delay).await;
            if self.stopping.load(Ordering::SeqCst) {
                return;
            }
            if let Err(error) = self.ensure().await {
                tracing::error!(%error, "failed to restart plugin host");
                return;
            }
            for request in requests {
                self.clone().load(request).await;
            }
            self.emit(HostEvent::Restarted);
        })
    }

    pub(super) async fn load(self: Arc<Self>, request: LoadRequest) -> LoadResult {
        let key = request.location.key();
        let running = {
            let mut locations = self.locations.lock();
            let state = locations.entry(key.clone()).or_default();
            state.reference = Some(request.location.clone());
            state.request = Some(request.clone());
            state.running.clone()
        };
        let this = self.clone();
        let blocked = request.blocked.clone();
        let resolution = supervisor::resolve(
            &request.internal,
            &request.operations,
            &running,
            move |operation| {
                let this = this.clone();
                let blocked = blocked.clone();
                let operation = operation.clone();
                async move { this.load_module(&operation, blocked.as_deref()).await }
            },
        )
        .await;

        let packages: Vec<&Loaded> = resolution.package_entries();
        let in_sidecar = self
            .with(&request.location, |s| s.in_sidecar)
            .unwrap_or(false);
        let mut inventory = resolution.failures.clone();
        if !packages.is_empty() || in_sidecar {
            match self.ensure().await {
                Ok(sidecar) => {
                    let params = json!({
                        "location": key,
                        "ref": request.location,
                        "info": request.info,
                        "plugins": packages.iter().map(|p| json!({ "target": p.target, "revision": p.revision })).collect::<Vec<_>>(),
                        "failures": resolution.failures,
                    });
                    self.locations
                        .lock()
                        .entry(key.clone())
                        .or_default()
                        .activating += 1;
                    let activated = sidecar.request("location.activate", params).await;
                    if let Some(state) = self.locations.lock().get_mut(&key) {
                        state.activating = state.activating.saturating_sub(1);
                    }
                    match activated {
                        Ok(value) => {
                            let activation: Activation =
                                serde_json::from_value(value).unwrap_or_default();
                            inventory = activation.inventory.clone();
                            let mut locations = self.locations.lock();
                            let state = locations.entry(key.clone()).or_default();
                            state.in_sidecar = true;
                            state.hooks = activation.hooks;
                            let domains: HashSet<String> = activation.domains.into_iter().collect();
                            for domain in state.domains.union(&domains) {
                                *state.revisions.entry(domain.clone()).or_default() += 1;
                            }
                            state.domains = domains;
                            state.rpc = activation.rpc;
                        }
                        Err(error) => {
                            tracing::error!(%error, location = %request.location.directory, "failed to activate plugins")
                        }
                    }
                }
                Err(error) => tracing::error!(%error, "plugin host unavailable"),
            }
        }
        {
            let mut locations = self.locations.lock();
            let state = locations.entry(key).or_default();
            state.running = resolution.packages.clone();
            state.inventory = inventory.clone();
        }
        self.emit(HostEvent::PluginsChanged {
            location: request.location.clone(),
            activation: true,
        });
        LoadResult {
            resolution,
            packages: inventory,
        }
    }

    async fn load_module(
        self: Arc<Self>,
        operation: &Operation,
        blocked: Option<&BlockedFnRef>,
    ) -> LoadOutcome {
        let Operation::Add { target, .. } = operation else {
            return LoadOutcome::Blocked;
        };
        let absolute = Path::new(target).has_root();
        let version = target.rfind('@');
        let unversioned = if absolute || version.is_none_or(|v| v == 0) {
            target.as_str()
        } else {
            &target[..version.unwrap_or(0)]
        };
        // The policy check sees what npm would install (a registry name, a
        // resolved path, or a Git/URL source) alongside the spec as written
        // (2.5.1 #69172).
        if let Some(blocked) = blocked {
            let installed = crate::npm::installs(target);
            let seen = installed.as_deref().unwrap_or(unversioned);
            if blocked(seen, unversioned) {
                return LoadOutcome::Blocked;
            }
        }
        let failed = |message: &str, cause: String| {
            let r = format!("err_{:08x}", rand::random::<u32>());
            tracing::warn!(target = %target, r#ref = %r, %cause, "failed to load plugin");
            LoadOutcome::Failed {
                error: message.to_string(),
                r#ref: Some(r),
            }
        };
        let sidecar = match self.ensure().await {
            Ok(sidecar) => sidecar,
            Err(error) => return failed("Plugin failed to load", error),
        };
        let install = if absolute {
            None
        } else {
            let (installed, exists) = self.npm.resolve(target);
            if exists {
                Some(installed)
            } else {
                let bun = match self.bun.resolve().await {
                    Ok(bun) => bun,
                    Err(error) => return failed("Plugin failed to load", error),
                };
                match self.npm.add(&bun, target).await {
                    Ok(installed) => Some(installed),
                    Err(error) => return failed("Plugin failed to load", error.to_string()),
                }
            }
        };
        match sidecar
            .request(
                "module.load",
                json!({ "operation": operation, "install": install }),
            )
            .await
        {
            Ok(value) => match serde_json::from_value::<ModuleLoad>(value) {
                Ok(ModuleLoad::Loaded {
                    id,
                    revision,
                    features,
                    source,
                }) => LoadOutcome::Loaded(Loaded {
                    id,
                    target: target.clone(),
                    revision,
                    source,
                    features,
                }),
                Ok(ModuleLoad::Failed { error, r#ref }) => LoadOutcome::Failed { error, r#ref },
                Err(error) => failed("Plugin failed to load", error.to_string()),
            },
            Err(error) => failed("Plugin failed to load", error.to_string()),
        }
    }
}

pub(super) async fn periodic_update_loop<F, Fut>(interval: Duration, mut tick: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    loop {
        tokio::time::sleep(interval).await;
        if !tick().await {
            return;
        }
    }
}

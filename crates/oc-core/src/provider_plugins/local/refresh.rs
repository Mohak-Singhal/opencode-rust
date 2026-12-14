//! Discovery rounds per location: refresh, reload on credential switch or config change, and subscriptions.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use futures::StreamExt;
use oc_ai::catalog::local::{Discovered, Kind, Source};
use serde_json::Value;

use super::{Cached, Loaded, LocalProviders, Location, Shows, Slot};
use crate::provider_plugins::local::discovery::{
    Client, has, index, lmstudio, model, ollama_show, ollama_tags, sort_by_key, str_of, vllm,
};

impl LocalProviders {
    /// The discovered providers of location `key` the catalog applies (non-empty inventories, plugin order).
    pub fn discovered(&self, key: &str) -> Vec<Discovered> {
        let Some(location) = self.location(key) else {
            return vec![];
        };
        Kind::ALL
            .into_iter()
            .zip(&location.slots)
            .filter_map(|(kind, slot)| {
                let loaded = slot.loaded.read().clone();
                if loaded.models.is_empty() {
                    return None;
                }
                let source = slot.source.read().clone();
                Some(Discovered {
                    kind,
                    base_url: source.base_url.clone(),
                    api_key: source.api_key.clone(),
                    connected: loaded.connected,
                    models: loaded.models,
                })
            })
            .collect()
    }

    pub(super) fn enabled_at(&self, key: &str, kind: Kind) -> bool {
        self.plugins
            .upgrade()
            .is_some_and(|p| p.builtin_enabled(key, kind.plugin_id()))
    }

    /// `ctx.integration.reload()` then `ctx.provider.reload()`, after recording the integrations the location
    /// announced (taken before the change).
    pub(super) async fn before_reload(&self, key: &str) {
        if let Some(plugins) = self.plugins.upgrade() {
            plugins.baseline(key, "integration").await;
        }
    }

    pub(super) async fn reload(&self, key: &str) {
        if let Some(plugins) = self.plugins.upgrade() {
            plugins.integrations_changed(key);
            plugins.provider_reload(key);
            plugins.flush_notices(key).await;
        }
    }

    /// The `attempt` of every round: `refresh()`, and a failure reported once per outage, only for a configured
    /// endpoint and only while its source is current (a reload doesn't wait for the attempt in flight).
    pub(super) async fn refresh(&self, location: &Location, kind: Kind) {
        if !self.enabled_at(&location.key, kind) {
            return;
        }
        let slot = &location.slots[index(kind)];
        let source = slot.source.read().clone();
        let (connected, models) = match self.discover(&location.key, kind, slot, &source).await {
            Ok(found) => {
                slot.failing.store(false, Ordering::SeqCst);
                match found {
                    Some(found) => found,
                    None => return,
                }
            }
            Err(cause) => {
                if Arc::ptr_eq(&source, &slot.source.read())
                    && source.explicit
                    && !slot.failing.swap(true, Ordering::SeqCst)
                {
                    tracing::warn!(baseURL = %source.base_url, cause = %cause, "failed to discover {} models", kind.name());
                }
                return;
            }
        };
        let _applying = location.applying.lock().await;
        {
            let loaded = slot.loaded.read();
            if !Arc::ptr_eq(&source, &slot.source.read())
                || (loaded.items == models && loaded.connected == connected)
            {
                return;
            }
        }
        let booting = location.booting.load(Ordering::SeqCst);
        if !booting {
            self.before_reload(&location.key).await;
        }
        let mapped = models.iter().map(|item| model(kind, item)).collect();
        *slot.loaded.write() = Loaded {
            items: models,
            connected,
            models: mapped,
        };
        if !booting {
            self.reload(&location.key).await;
        }
    }

    /// `discover()`: the cached answer for the source's root when it is recent and for the same key, else a new
    /// request (one at a time per root). The key is the active connection's, else the configured one. `Ok(None)`:
    /// nothing to discover, or no answer yet.
    pub(super) async fn discover(
        &self,
        key: &str,
        kind: Kind,
        slot: &Slot,
        source: &Source,
    ) -> Result<Option<(bool, Vec<Value>)>, String> {
        let Some(root) = source.root.clone() else {
            return Ok(None);
        };
        let shared = &self.shared[index(kind)];
        let lock = shared.locks.lock().entry(root.clone()).or_default().clone();
        let _permit = lock.lock().await;
        // A key saved with /connect or set in the integration's env variable wins over config, as it does for
        // requests.
        let (connected, active) = self.active_credential(key, kind, slot).await;
        let api_key = active.or_else(|| source.api_key.clone());
        let interval = *self.interval.read();
        {
            let mut discovery = shared.discovery.lock();
            let cached = discovery.get(&root);
            if let Some(cached) = cached
                && cached.api_key == api_key
                && cached.checked.elapsed() < interval
            {
                return Ok(cached.models.clone().map(|m| (connected, m)));
            }
            let models = cached
                .filter(|c| c.api_key == api_key)
                .and_then(|c| c.models.clone());
            discovery.insert(
                root.clone(),
                Cached {
                    checked: Instant::now(),
                    api_key: api_key.clone(),
                    models,
                },
            );
        }
        let client = Client {
            http: &self.http,
            source,
            api_key: api_key.as_deref(),
        };
        let models = match kind {
            Kind::LmStudio => lmstudio(&client).await?,
            Kind::Ollama => self.ollama(&client, &root).await?,
            Kind::Vllm => vllm(&client).await?,
        };
        shared.discovery.lock().insert(
            root,
            Cached {
                checked: Instant::now(),
                api_key: api_key.clone(),
                models: Some(models.clone()),
            },
        );
        Ok(Some((connected, models)))
    }

    /// Ollama: the tags, then each model's `/api/show` answer unless its digest is unchanged; models whose answer
    /// failed are left out (and asked again next time).
    pub(super) async fn ollama(
        &self,
        client: &Client<'_>,
        root: &str,
    ) -> Result<Vec<Value>, String> {
        let shows = &self.shared[index(Kind::Ollama)].shows;
        let previous = {
            let mut shows = shows.lock();
            let api_key = client.api_key.map(String::from);
            let previous = shows
                .get(root)
                .filter(|s| s.api_key == api_key)
                .map(|s| s.entries.clone())
                .unwrap_or_default();
            shows.insert(
                root.to_string(),
                Shows {
                    api_key,
                    entries: previous.clone(),
                },
            );
            previous
        };
        let response = client.get_json("/api/tags", &ollama_tags()).await?;
        let mut summaries: Vec<Value> = response["models"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| !str_of(m, "model").is_empty())
            .collect();
        sort_by_key(&mut summaries, "model");
        let show_schema = ollama_show();
        let results: Vec<Option<(String, String, Value)>> =
            futures::stream::iter(summaries.into_iter().map(|summary| {
                let (previous, show_schema) = (&previous, &show_schema);
                async move {
                    let name = str_of(&summary, "model").to_string();
                    let digest = str_of(&summary, "digest").to_string();
                    let info = match previous.get(&name) {
                        Some((saved, info)) if *saved == digest => info.clone(),
                        _ => client
                            .post_json(
                                "/api/show",
                                serde_json::json!({ "model": name }),
                                show_schema,
                            )
                            .await
                            .ok()?,
                    };
                    let mut item = summary;
                    item["show"] = info;
                    Some((name, digest, item))
                }
            }))
            .buffered(4)
            .collect()
            .await;
        let mut entries = HashMap::new();
        let mut models = Vec::new();
        for (name, digest, item) in results.into_iter().flatten() {
            entries.insert(name, (digest, item["show"].clone()));
            if has(item["show"].get("capabilities"), "completion") == Some(true) {
                models.push(item);
            }
        }
        shows.lock().insert(
            root.to_string(),
            Shows {
                api_key: client.api_key.map(String::from),
                entries,
            },
        );
        Ok(models)
    }

    /// `ProviderRefresh.onSwitch`: the integration's active credential switched, so each started location's plugin
    /// asks again in the background (a slow endpoint doesn't hold up the next event).
    pub(super) fn switched(&self, kind: Kind) {
        let Some(me) = self.me.upgrade() else { return };
        let targets: Vec<Arc<Location>> = self
            .locations
            .lock()
            .values()
            .filter(|l| l.started.load(Ordering::SeqCst))
            .cloned()
            .collect();
        for location in targets {
            let me = me.clone();
            tokio::spawn(async move { me.refresh(&location, kind).await });
        }
    }

    /// `config.updated`: each plugin whose endpoint or key changed forgets its inventory, reloads, and asks again.
    pub(super) fn subscribe(&self, runtime: &tokio::runtime::Handle) {
        let me = self.me.clone();
        let bus = self.bus.clone();
        self.subscribed.call_once(|| {
            let mut events = bus.subscribe();
            runtime.spawn(async move {
                loop {
                    let event = match events.recv().await {
                        Ok(event) => event,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return,
                    };
                    if event.kind == "credential.switched" {
                        let Some(me) = me.upgrade() else { return };
                        let Some(kind) = event
                            .data
                            .get("integrationID")
                            .and_then(Value::as_str)
                            .and_then(Kind::from_provider_id)
                        else {
                            continue;
                        };
                        me.switched(kind);
                        continue;
                    }
                    if event.kind != "config.updated" {
                        continue;
                    }
                    let Some(me) = me.upgrade() else { return };
                    if me.follow_rebuilds.load(Ordering::SeqCst) {
                        continue;
                    }
                    let Some(directory) = event
                        .location
                        .as_ref()
                        .map(|l| crate::location::canonical_directory(&l.directory))
                    else {
                        continue;
                    };
                    let targets: Vec<Arc<Location>> = me
                        .locations
                        .lock()
                        .values()
                        .filter(|l| {
                            l.started.load(Ordering::SeqCst)
                                && crate::location::canonical_directory(&l.key) == directory
                        })
                        .cloned()
                        .collect();
                    for location in targets {
                        for kind in Kind::ALL {
                            let (me, location) = (me.clone(), location.clone());
                            tokio::spawn(async move { me.config_reload(&location, kind).await });
                        }
                    }
                }
            });
        });
    }

    /// `reload()` of one plugin.
    pub(super) async fn config_reload(&self, location: &Location, kind: Kind) {
        if !self.enabled_at(&location.key, kind) {
            return;
        }
        let slot = &location.slots[index(kind)];
        {
            let _applying = location.applying.lock().await;
            let next = self.source(kind, &location.entries.read());
            {
                let current = slot.source.read();
                if next.base_url == current.base_url
                    && next.api_key == current.api_key
                    && next.root == current.root
                {
                    return;
                }
            }
            self.before_reload(&location.key).await;
            *slot.source.write() = Arc::new(next);
            *slot.loaded.write() = Loaded::default();
            slot.failing.store(false, Ordering::SeqCst);
            self.reload(&location.key).await;
        }
        self.refresh(location, kind).await;
    }
}

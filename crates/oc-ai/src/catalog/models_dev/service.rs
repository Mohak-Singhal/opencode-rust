//! The [`ModelsDev`] service: memoized catalog, cache reads and writes, and refresh.

use super::normalize::decode_snapshot;
use super::sources::{
    Cached, CachedCatalogText, CatalogCache, FetchError, HttpGet, HttpResponse, ModelsDevError,
    ModelsDevOptions, ReqwestGet, bundled, decode_meta, normalize_text_off_worker, now_ms,
    off_worker, transient,
};
use super::{
    CATALOG_PATH, DEFAULT_SOURCE, FETCH_TIMEOUT, SNAPSHOT, Snapshot, TTL, body_digest, cache_key,
    legacy_cache_keys,
};
use crate::json::Object;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The models.dev service: memoized catalog, cache, refresh.
/// Memoized optional normalizations by (flag, flag): (generation, snapshots).
type OptionsMemo = std::collections::HashMap<(bool, bool), (u64, Arc<Vec<Snapshot>>)>;

pub struct ModelsDev {
    options: ModelsDevOptions,
    cache: Arc<dyn CatalogCache>,
    http: Arc<dyn HttpGet>,
    key: String,
    meta_key: String,
    memo: parking_lot::Mutex<Option<Arc<Vec<Snapshot>>>>,
    /// Optional normalizations share a generation but never overwrite the default catalog.
    options_memo: parking_lot::Mutex<OptionsMemo>,
    /// Bumped (under `memo`) by every [`ModelsDev::invalidate`], so a read that began before one is not memoized.
    generation: std::sync::atomic::AtomicU64,
    populating: tokio::sync::Mutex<()>,
    lock: tokio::sync::Mutex<()>,
    /// The startup cleanup of the v1 cache rows (done once, before the first read).
    started: tokio::sync::OnceCell<()>,
    events: tokio::sync::broadcast::Sender<()>,
    /// Set by [`ModelsDev::refresh_on_first_use`]: the service starts its refresh loop when it is first used.
    lazy_refresh: parking_lot::Mutex<Option<std::sync::Weak<ModelsDev>>>,
}

impl ModelsDev {
    pub fn new(
        options: ModelsDevOptions,
        cache: Arc<dyn CatalogCache>,
        http: Arc<dyn HttpGet>,
    ) -> Self {
        let key = cache_key(options.source());
        let meta_key = format!("{key}:meta");
        let (events, _) = tokio::sync::broadcast::channel(16);
        Self {
            options,
            cache,
            http,
            key,
            meta_key,
            memo: parking_lot::Mutex::new(None),
            options_memo: parking_lot::Mutex::new(std::collections::HashMap::new()),
            generation: std::sync::atomic::AtomicU64::new(0),
            populating: tokio::sync::Mutex::new(()),
            lock: tokio::sync::Mutex::new(()),
            started: tokio::sync::OnceCell::new(),
            events,
            lazy_refresh: parking_lot::Mutex::new(None),
        }
    }

    /// Production service with the reqwest client.
    pub fn with_reqwest(options: ModelsDevOptions, cache: Arc<dyn CatalogCache>) -> Self {
        Self::new(options, cache, Arc::new(ReqwestGet::default()))
    }

    pub fn cache_key(&self) -> &str {
        &self.key
    }

    pub fn options(&self) -> &ModelsDevOptions {
        &self.options
    }

    /// `ModelsDev.Event.Refreshed` notifications.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<()> {
        self.events.subscribe()
    }

    /// Free the multi-MB rows cached under earlier keys (done when the service is built upstream, here before its
    /// first use).
    async fn start(&self) {
        self.started
            .get_or_init(|| async {
                for legacy in legacy_cache_keys(&self.key) {
                    self.cache.remove(&legacy).await;
                    self.cache.remove(&format!("{legacy}:meta")).await;
                }
            })
            .await;
    }

    async fn load_from_cache(&self) -> Option<Cached> {
        // Body extraction without building the entry's DOM: the entry wraps the whole
        // catalog text, so a `Value` parse peaks at several times the text size.
        match self.cache.catalog_text(&self.key).await {
            CachedCatalogText::Text(text) => Some(Cached { text }),
            CachedCatalogText::Invalid => {
                self.cache.remove(&self.key).await;
                self.cache.remove(&self.meta_key).await;
                None
            }
            CachedCatalogText::Missing => None,
        }
    }

    /// `GET <source><path>`: 2 retries on transport errors / transient statuses (jittered exponential
    /// backoff from 200 ms), non-2xx fails, everything within 10 s.
    async fn fetch_path(&self, path: &str, etag: Option<&str>) -> Result<HttpResponse, FetchError> {
        let url = format!("{}{path}", self.options.source());
        let attempt = async {
            let mut delay = 200.0f64;
            let mut retries = 0;
            loop {
                let result = self.http.get(&url, &self.options.user_agent, etag).await;
                let retry = match &result {
                    Err(_) => true,
                    Ok(r) => transient(r.status),
                };
                if retry && retries < 2 {
                    retries += 1;
                    let jitter = 0.8 + rand::random::<f64>() * 0.4;
                    tokio::time::sleep(Duration::from_millis((delay * jitter) as u64)).await;
                    delay *= 2.0;
                    continue;
                }
                let response = result.map_err(|message| FetchError {
                    status: None,
                    message,
                })?;
                if !(200..300).contains(&response.status) {
                    return Err(FetchError {
                        status: Some(response.status),
                        message: format!(
                            "StatusCode: non 2xx status code ({} GET {url})",
                            response.status
                        ),
                    });
                }
                return Ok(response);
            }
        };
        tokio::time::timeout(FETCH_TIMEOUT, attempt)
            .await
            .map_err(|_| FetchError {
                status: None,
                message: "Request timed out".into(),
            })?
    }

    /// `fetchApi(etag)`: the v2 catalog; a custom mirror that has none (404) may serve the v1 catalog,
    /// which is converted when decoded.
    async fn fetch_api(&self, etag: Option<&str>) -> Result<HttpResponse, FetchError> {
        match self.fetch_path(CATALOG_PATH, etag).await {
            Err(FetchError {
                status: Some(404), ..
            }) if self.options.source() != DEFAULT_SOURCE => {
                self.fetch_path("/api.json", etag).await
            }
            other => other,
        }
    }

    async fn write_meta(
        &self,
        updated_at: f64,
        digest: Option<&str>,
        etag: Option<&str>,
    ) -> Result<(), String> {
        let mut value = Object::new();
        value.insert("updatedAt".into(), crate::json::num(updated_at));
        if let Some(digest) = digest.filter(|d| !d.is_empty()) {
            value.insert("digest".into(), json!(digest));
        }
        if let Some(etag) = etag.filter(|e| !e.is_empty()) {
            value.insert("etag".into(), json!(etag));
        }
        self.cache.set(&self.meta_key, Value::Object(value)).await
    }

    /// Best-effort: a cache-write failure never fails the catalog.
    async fn write_cache(&self, text: &str, etag: Option<&str>, digest: Option<String>) {
        let digest = digest.unwrap_or_else(|| body_digest(text));
        let updated_at = now_ms();
        let value =
            json!({"updatedAt": crate::json::num(updated_at), "digest": digest, "body": text});
        let result = match self.cache.set(&self.key, value).await {
            Ok(()) => self.write_meta(updated_at, Some(&digest), etag).await,
            Err(cause) => Err(cause),
        };
        if let Err(cause) = result {
            tracing::warn!(cause = %cause, "Failed to cache models.dev catalog");
        }
    }

    async fn fetch_and_write(&self) -> Result<String, ModelsDevError> {
        let response = self.fetch_api(None).await?;
        self.write_cache(&response.body, response.etag.as_deref(), None)
            .await;
        Ok(response.body)
    }

    async fn populate(&self) -> Result<Arc<Vec<Snapshot>>, ModelsDevError> {
        if let Some(file) = &self.options.file
            && let Ok(text) = tokio::fs::read_to_string(file).await
            && let Some(Ok(snapshots)) = off_worker(move || decode_snapshot(&text)).await
        {
            return Ok(Arc::new(snapshots));
        }
        if self.options.file.is_none()
            && let Some(cached) = self.load_from_cache().await
            && let Ok(snapshots) = normalize_text_off_worker(cached.text, true, false).await
        {
            return Ok(Arc::new(snapshots));
        }
        if self.options.snapshot {
            // Share the bundled decode instead of deep-cloning the whole catalog
            // (previously a second full copy stayed resident in the memo).
            crate::catalog::registry::ramprof("populate snapshot branch (Arc share)");
            return Ok(bundled());
        }
        if !self.options.fetch {
            return Ok(Arc::new(vec![]));
        }
        let _guard = self.lock.lock().await;
        if self.options.file.is_none()
            && let Some(stored) = self.load_from_cache().await
            && let Ok(snapshots) = normalize_text_off_worker(stored.text, true, false).await
        {
            return Ok(Arc::new(snapshots));
        }
        normalize_text_off_worker(self.fetch_and_write().await?, true, false)
            .await
            .map(Arc::new)
    }

    /// Already-memoized catalog without triggering lazy loading or refresh.
    pub fn cached(&self) -> Option<Arc<Vec<Snapshot>>> {
        self.memo.lock().clone()
    }

    /// The memoized catalog (single-flight; failures are not memoized).
    pub async fn get(&self) -> Result<Arc<Vec<Snapshot>>, ModelsDevError> {
        self.start().await;
        self.start_pending_refresh();
        if let Some(value) = self.memo.lock().clone() {
            return Ok(value);
        }
        let _flight = self.populating.lock().await;
        loop {
            if let Some(value) = self.memo.lock().clone() {
                return Ok(value);
            }
            let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
            let value = self.populate().await?;
            crate::catalog::registry::ramprof("populate done");
            let mut memo = self.memo.lock();
            if self.generation.load(std::sync::atomic::Ordering::SeqCst) == generation {
                *memo = Some(value.clone());
                return Ok(value);
            }
            // A refresh replaced the catalog while this read decoded the previous one: read it again.
        }
    }

    /// The same models.dev source with the two upstream opt-in normalization flags.
    /// Cached separately by generation so a catalog refresh invalidates both variants.
    pub async fn get_with_options(
        &self,
        recommended: bool,
        speeds: bool,
    ) -> Result<Arc<Vec<Snapshot>>, ModelsDevError> {
        // The canonical catalog already applies `recommended_api` (2.4.6 removed the flag),
        // so a recommended-only request is satisfied by the canonical catalog and never
        // builds a second full copy. Only the speeds variant remains an option.
        if !speeds {
            return self.get().await;
        }
        // Get the canonical catalog first: it owns single-flight fetching, refresh and cache.
        let default = self.get().await?;
        let generation = self.generation.load(std::sync::atomic::Ordering::SeqCst);
        if let Some((revision, cached)) = self
            .options_memo
            .lock()
            .get(&(recommended, speeds))
            .cloned()
            && revision == generation
        {
            return Ok(cached);
        }
        let raw = if let Some(file) = &self.options.file {
            tokio::fs::read_to_string(file).await.ok()
        } else {
            self.load_from_cache().await.map(|stored| stored.text)
        };
        let raw = raw.or_else(|| self.options.snapshot.then(|| SNAPSHOT.to_string()));
        let Some(raw) = raw else {
            // No canonical catalog text was available (e.g. a failed best-effort
            // cache write). Never synthesize unsupported modes from stale data.
            return Ok(default);
        };
        let result = match normalize_text_off_worker(raw, recommended, speeds).await {
            Ok(result) => result,
            Err(_) => return Ok(default),
        };
        let result = Arc::new(result);
        // A refresh may have invalidated the source while normalization ran.
        if self.generation.load(std::sync::atomic::Ordering::SeqCst) != generation {
            return Box::pin(self.get_with_options(recommended, speeds)).await;
        }
        self.options_memo
            .lock()
            .insert((recommended, speeds), (generation, result.clone()));
        Ok(result)
    }

    /// Drop the memoized catalog.
    /// Monotonic source generation: bumps whenever the catalog source is invalidated.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn invalidate(&self) {
        let mut memo = self.memo.lock();
        *memo = None;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.options_memo.lock().clear();
    }

    /// `refresh(force)`: skip a fresh check (< 5 min) unless forced, revalidate with the stored `ETag`,
    /// and treat a 304 or a byte-identical body as unchanged (only the check time is recorded). Errors
    /// are logged (`"Failed to fetch models.dev"`) and ignored. Returns whether the catalog changed.
    pub async fn refresh(&self, force: bool) -> bool {
        self.start().await;
        let _guard = self.lock.lock().await;
        let result: Result<bool, ModelsDevError> = async {
            let stored = match self.cache.get(&self.meta_key).await {
                Some(meta) => decode_meta(&meta),
                None => self
                    .cache
                    .get(&self.key)
                    .await
                    .as_ref()
                    .and_then(decode_meta),
            };
            if !force
                && let Some(stored) = &stored
                && now_ms() - stored.updated_at < TTL.as_millis() as f64
            {
                return Ok(false);
            }
            let etag = if force {
                None
            } else {
                stored.as_ref().and_then(|s| s.etag.as_deref())
            };
            let response = match self.fetch_api(etag).await {
                Ok(response) => Some(response),
                Err(FetchError {
                    status: Some(304), ..
                }) => None,
                Err(error) => return Err(error.into()),
            };
            let digest = response.as_ref().map(|r| body_digest(&r.body));
            // models.dev rarely changes between polls; skip invalidation and the Refreshed event for an
            // unchanged catalog so downstream provider/model update listeners stay quiet.
            if !force
                && let Some(stored) = &stored
                && (response.is_none() || stored.digest == digest)
            {
                let etag = response
                    .as_ref()
                    .and_then(|r| r.etag.clone())
                    .or_else(|| stored.etag.clone());
                self.write_meta(now_ms(), stored.digest.as_deref(), etag.as_deref())
                    .await
                    .map_err(ModelsDevError)?;
                return Ok(false);
            }
            let Some(response) = response else {
                return Ok(false);
            };
            normalize_text_off_worker(response.body.clone(), false, false).await?;
            self.write_cache(&response.body, response.etag.as_deref(), digest)
                .await;
            self.invalidate();
            let _ = self.events.send(());
            Ok(true)
        }
        .await;
        match result {
            Ok(changed) => changed,
            Err(cause) => {
                tracing::error!(cause = %cause, "Failed to fetch models.dev");
                false
            }
        }
    }

    /// Start the refresh loop when the service is first used, like upstream's lazily built `ModelsDev`
    /// layer, which forks its refresh when the first location needs the catalog.
    pub fn refresh_on_first_use(self: &Arc<Self>) {
        *self.lazy_refresh.lock() = Some(Arc::downgrade(self));
    }

    /// Start the refresh loop set up by [`ModelsDev::refresh_on_first_use`], if it has not started yet.
    pub fn start_pending_refresh(&self) {
        let lazy = self.lazy_refresh.lock().take();
        if let Some(this) = lazy.and_then(|w| w.upgrade()) {
            this.spawn_refresh_loop();
        }
    }

    /// Start the refresh loop (immediately, then every 5 minutes) when fetching is enabled.
    pub fn spawn_refresh_loop(self: &Arc<Self>) -> Option<tokio::task::JoinHandle<()>> {
        if !self.options.fetch {
            return None;
        }
        let this = self.clone();
        Some(tokio::spawn(async move {
            loop {
                this.refresh(false).await;
                tokio::time::sleep(TTL).await;
            }
        }))
    }
}

// ---------------------------------------------------------------------------------------------
// Integrations
// ---------------------------------------------------------------------------------------------

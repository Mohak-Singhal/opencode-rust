//! Catalog inputs: the bundled snapshot, the cache and HTTP seams, and [`ModelsDevOptions`].

use super::normalize::{
    decode_catalog, normalize_streaming, normalize_with_options, normalize_with_recommended,
};
use super::{DEFAULT_SOURCE, SNAPSHOT, Snapshot};
use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

static BUNDLED: OnceLock<Arc<Vec<Snapshot>>> = OnceLock::new();

/// The bundled snapshot, decoded and normalized once per process.
pub fn bundled() -> Arc<Vec<Snapshot>> {
    let out = BUNDLED
        .get_or_init(|| {
            Arc::new(
                // 2.4.6 parity: the canonical catalog already applies `recommended_api`.
                normalize_streaming(SNAPSHOT, true, false)
                    .or_else(|_| {
                        decode_catalog(SNAPSHOT).map(|c| normalize_with_recommended(&c, true))
                    })
                    .unwrap_or_default(),
            )
        })
        .clone();
    crate::catalog::registry::ramprof("bundled() returned");
    out
}

/// Runs catalog decoding or normalizing on the blocking pool. The catalog is megabytes of JSON: on a runtime
/// worker that work (seconds in a debug build) stalls the server's other requests, such as a TUI's first reads of
/// the session it opens, until a location's boot has its models. `None` when the runtime shuts down meanwhile.
pub(super) async fn off_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let span = tracing::Span::current();
    match tokio::task::spawn_blocking(move || span.in_scope(work)).await {
        Ok(value) => Some(value),
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(_) => None,
    }
}

const CANCELLED: &str = "models.dev catalog work cancelled";

/// Normalize catalog text off the runtime's workers, streaming provider by
/// provider so the whole-catalog DOM never exists (see [`normalize_streaming`]);
/// v1 texts fall back to the DOM path inside the same worker.
pub(super) async fn normalize_text_off_worker(
    text: String,
    recommended: bool,
    speeds: bool,
) -> Result<Vec<Snapshot>, ModelsDevError> {
    crate::catalog::registry::ramprof("normalize_text_off_worker before");
    let result = off_worker(move || {
        normalize_streaming(&text, recommended, speeds).or_else(|_| {
            decode_catalog(&text)
                .map(|catalog| normalize_with_options(&catalog, recommended, speeds))
        })
    })
    .await;
    crate::catalog::registry::ramprof("normalize_text_off_worker after");
    result
        .ok_or_else(|| ModelsDevError(CANCELLED.into()))?
        .map_err(ModelsDevError)
}

// ---------------------------------------------------------------------------------------------
// Cache + HTTP abstractions
// ---------------------------------------------------------------------------------------------

/// Result of reading a cached catalog entry's body text without materialising its
/// whole JSON DOM (the entry is `{"updatedAt":…,"digest":…,"body":<catalog text>}`).
pub enum CachedCatalogText {
    /// No entry under the key.
    Missing,
    /// Entry exists but does not have the expected shape; callers drop it.
    Invalid,
    /// The catalog body text.
    Text(String),
}

/// KV storage for the cached catalog (`KV.Service`; SQLite `kv` table in production).
#[async_trait]
pub trait CatalogCache: Send + Sync {
    async fn get(&self, key: &str) -> Option<Value>;
    async fn set(&self, key: &str, value: Value) -> Result<(), String>;
    async fn remove(&self, key: &str);

    /// Body text of a catalog cache entry. Default: via [`CatalogCache::get`] DOM
    /// (validates `updatedAt` is a number and `digest`, when present, is a string —
    /// the shape `load_from_cache` enforced before). Backends with raw text storage
    /// override this to avoid building the DOM.
    async fn catalog_text(&self, key: &str) -> CachedCatalogText {
        let Some(value) = self.get(key).await else {
            return CachedCatalogText::Missing;
        };
        let Some(o) = value.as_object() else {
            return CachedCatalogText::Invalid;
        };
        if o.get("updatedAt").and_then(Value::as_f64).is_none() {
            return CachedCatalogText::Invalid;
        }
        match o.get("digest") {
            None | Some(Value::String(_)) => {}
            Some(_) => return CachedCatalogText::Invalid,
        }
        match o.get("body").and_then(Value::as_str) {
            Some(body) => CachedCatalogText::Text(body.to_string()),
            None => CachedCatalogText::Invalid,
        }
    }
}

/// In-memory cache.
#[derive(Default)]
pub struct MemoryCache {
    pub values: parking_lot::Mutex<IndexMap<String, Value>>,
}

#[async_trait]
impl CatalogCache for MemoryCache {
    async fn get(&self, key: &str) -> Option<Value> {
        self.values.lock().get(key).cloned()
    }
    async fn set(&self, key: &str, value: Value) -> Result<(), String> {
        self.values.lock().insert(key.to_string(), value);
        Ok(())
    }
    async fn remove(&self, key: &str) {
        self.values.lock().shift_remove(key);
    }
}

/// A raw HTTP response.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
    /// The `ETag` response header.
    pub etag: Option<String>,
}

/// `GET url` with a `User-Agent` header and, when given, `If-None-Match` (one attempt; retries are
/// applied by [`ModelsDev`]).
#[async_trait]
pub trait HttpGet: Send + Sync {
    async fn get(
        &self,
        url: &str,
        user_agent: &str,
        if_none_match: Option<&str>,
    ) -> Result<HttpResponse, String>;
}

/// reqwest-backed [`HttpGet`].
pub struct ReqwestGet(pub reqwest::Client);

impl Default for ReqwestGet {
    fn default() -> Self {
        Self(oc_util::http::client())
    }
}

#[async_trait]
impl HttpGet for ReqwestGet {
    async fn get(
        &self,
        url: &str,
        user_agent: &str,
        if_none_match: Option<&str>,
    ) -> Result<HttpResponse, String> {
        let mut request = self.0.get(url).header("User-Agent", user_agent);
        if let Some(etag) = if_none_match {
            request = request.header("If-None-Match", etag);
        }
        for (k, v) in oc_util::trace::headers() {
            request = request.header(k, v);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let body = response.text().await.map_err(|e| e.to_string())?;
        Ok(HttpResponse { status, body, etag })
    }
}

/// `ModelsDev.Options`.
#[derive(Debug, Clone)]
pub struct ModelsDevOptions {
    /// Source origin (`OPENCODE_MODELS_URL`); empty → default.
    pub url: Option<String>,
    /// Local `api.json` override (`OPENCODE_MODELS_PATH`).
    pub file: Option<PathBuf>,
    /// Network fetch enabled (`!OPENCODE_DISABLE_MODELS_FETCH`).
    pub fetch: bool,
    /// Use the bundled snapshot as boot floor.
    pub snapshot: bool,
    /// `opencode/<channel>/<version>/<name>`.
    pub user_agent: String,
}

impl Default for ModelsDevOptions {
    fn default() -> Self {
        Self {
            url: None,
            file: None,
            fetch: true,
            snapshot: true,
            user_agent: "opencode/unknown/unknown/opencode".into(),
        }
    }
}

fn env_truthy(value: Option<String>) -> bool {
    value
        .map(|v| v == "1" || v.to_lowercase() == "true")
        .unwrap_or(false)
}

impl ModelsDevOptions {
    /// Options from `OPENCODE_MODELS_URL`, `OPENCODE_MODELS_PATH`, `OPENCODE_DISABLE_MODELS_FETCH`.
    pub fn from_env(user_agent: impl Into<String>) -> Self {
        Self {
            url: std::env::var("OPENCODE_MODELS_URL").ok(),
            file: std::env::var("OPENCODE_MODELS_PATH")
                .ok()
                .map(PathBuf::from),
            fetch: !env_truthy(std::env::var("OPENCODE_DISABLE_MODELS_FETCH").ok()),
            snapshot: true,
            user_agent: user_agent.into(),
        }
    }

    pub fn source(&self) -> &str {
        match self.url.as_deref() {
            Some(u) if !u.is_empty() => u,
            _ => DEFAULT_SOURCE,
        }
    }
}

/// `App.useragent`.
pub fn user_agent(channel: &str, version: &str, name: &str) -> String {
    format!("opencode/{channel}/{version}/{name}")
}

/// Fetch / populate failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct ModelsDevError(pub String);

pub(super) struct Cached {
    pub(super) text: String,
}

/// The stored check state (`CacheMeta`): when the catalog was last checked, its digest and `ETag`.
pub(super) struct Meta {
    pub(super) updated_at: f64,
    pub(super) digest: Option<String>,
    pub(super) etag: Option<String>,
}

pub(super) fn decode_meta(value: &Value) -> Option<Meta> {
    let o = value.as_object()?;
    let text = |key: &str| match o.get(key) {
        None => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => None,
    };
    Some(Meta {
        updated_at: o.get("updatedAt")?.as_f64()?,
        digest: text("digest")?,
        etag: text("etag")?,
    })
}

pub(super) fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

/// Transient statuses retried by `HttpClient.retryTransient`.
pub(super) fn transient(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

/// A failed fetch: the non-2xx status when the server answered.
pub(super) struct FetchError {
    pub(super) status: Option<u16>,
    pub(super) message: String,
}

impl From<FetchError> for ModelsDevError {
    fn from(error: FetchError) -> Self {
        ModelsDevError(error.message)
    }
}

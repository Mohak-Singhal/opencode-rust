//! Service construction, binary availability and daemon access.

use super::*;

impl PersistentPty {
    /// `makeLayer(options)`. Adopts `options.handoff` when given (failures are logged and the
    /// old daemon is abandoned). Never fails; the daemon is spawned lazily on first `create`.
    pub async fn new(global: &oc_util::Global, options: Options) -> Self {
        let root = options
            .root
            .clone()
            .unwrap_or_else(|| global.state.join("pty"));
        let resolver = options.binary.is_none().then(|| {
            BinaryResolver::new(
                global.bin.clone(),
                options.http.clone().unwrap_or_else(oc_util::http::client),
            )
        });
        let binary = options.binary.clone().unwrap_or_else(|| {
            memoized_binary(
                resolver
                    .clone()
                    .expect("resolver is built whenever options.binary is None"),
            )
        });
        let shell = options.shell.clone().unwrap_or_else(|| {
            let bin = global.bin.clone();
            Arc::new(move || shell_environment(&bin))
        });
        let id = options
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let daemon = DaemonTransport::new(root, id, binary, options.handoff.clone()).await;
        let (events, _) = broadcast::channel(256);
        PersistentPty {
            inner: Arc::new(Inner {
                daemon,
                events,
                current: Mutex::new(HashMap::new()),
                removing: Mutex::new(HashSet::new()),
                shell,
                handoff_expires_at: AtomicI64::new(0),
                resolver,
                installed: std::sync::OnceLock::new(),
                prefetching: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// `available` (true on every platform since 2.1; reported as `capabilities.persistentPty`).
    pub fn available(&self) -> bool {
        AVAILABLE
    }

    /// Whether pipe processes can run in the daemon without downloading its binary first: a daemon is running, the
    /// binary was injected, or it is installed (see [`BinaryResolver::installed`]). Upstream embeds the binary, so
    /// its `available` is always true; the port downloads it once (on the first terminal, or [`Self::prefetch`]).
    pub fn pipes_available(&self) -> bool {
        if self.inner.installed.get().is_some() || self.inner.daemon.is_owner() {
            return true;
        }
        let found = match &self.inner.resolver {
            None => true,
            Some(resolver) => resolver.installed().is_some(),
        };
        if found {
            let _ = self.inner.installed.set(());
        }
        found
    }

    /// Downloads and installs the pinned binary in the background when it is missing, so later shell commands run
    /// in the daemon. At most once per process; failures are only logged.
    pub fn prefetch(&self) {
        if self.pipes_available() || self.inner.prefetching.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(resolver) = self.inner.resolver.clone() else {
            return;
        };
        let weak = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            match resolver.resolve().await {
                Ok(_) => {
                    if let Some(inner) = weak.upgrade() {
                        let _ = inner.installed.set(());
                    }
                }
                Err(error) => tracing::warn!(error = %error, "failed to install opencode-pty"),
            }
        });
    }

    /// `persistent-pty.added` / `persistent-pty.removed` events.
    pub fn subscribe_events(&self) -> broadcast::Receiver<BusEvent> {
        self.inner.events.subscribe()
    }

    /// The underlying transport (runtime directory, ownership state).
    pub fn daemon(&self) -> &DaemonTransport {
        &self.inner.daemon
    }

    /// Scope finalizer: drop the owner connection (the daemon stops unless a handoff was prepared).
    pub fn close(&self) {
        self.inner.daemon.close();
    }

    pub(super) fn publish(&self, event: BusEvent) {
        let _ = self.inner.events.send(event);
    }

    pub(super) async fn request(&self, value: Value, start: bool) -> Result<wire::WireResponse> {
        Ok(self.inner.daemon.request(value, start).await?)
    }
}

/// `binary ??= resolveBinary(global.bin).catch(reset)`.
fn memoized_binary(resolver: BinaryResolver) -> BinaryFn {
    let cache: Arc<tokio::sync::Mutex<Option<String>>> = Arc::new(tokio::sync::Mutex::new(None));
    Arc::new(move || {
        let cache = cache.clone();
        let resolver = resolver.clone();
        Box::pin(async move {
            let mut cached = cache.lock().await;
            if let Some(path) = cached.as_ref() {
                return Ok(path.clone());
            }
            let path = resolver.resolve().await?;
            *cached = Some(path.clone());
            Ok(path)
        })
    })
}

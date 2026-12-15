//! `Machines` construction, home identity, enable/relay configuration,
//! Iroh endpoint start, and transfer permits (split from `machines` for
//! size; a second `impl Machines` block in a child module).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use oc_storage::Database;
use parking_lot::Mutex;
use rand::RngCore as _;
use ring::digest::{SHA256, digest};
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use crate::machine::driver::MachineDriver;
use crate::machine::identity::{self, IdentityKey, InvalidKey, SEED_BYTES};

use super::{KV_PREFIX, Machines, StoredMachine, relay_policy};

impl Machines {
    pub fn new(db: Database, data_dir: impl Into<PathBuf>) -> Arc<Self> {
        let mut instances = HashMap::new();
        let mut keys = HashMap::new();
        if let Ok((entries, _)) = db.kv_scan(KV_PREFIX, None, Some(1000)) {
            for (_, val) in entries {
                if let Ok(rec) = serde_json::from_value::<StoredMachine>(val) {
                    instances.insert(rec.id.clone(), MachineDriver::new(rec.id.clone()));
                    if let Some(key) = rec.key {
                        keys.insert(rec.id, key);
                    }
                }
            }
        }
        Arc::new(Self {
            db,
            data_dir: data_dir.into(),
            instances: Mutex::new(instances),
            keys: Mutex::new(keys),
            invitations: Mutex::new(HashMap::new()),
            links: Mutex::new(HashMap::new()),
            forwards: Mutex::new(HashMap::new()),
            linking: AsyncMutex::new(()),
            identity_cache: Mutex::new(None),
            custom_relays: Mutex::new(false),
            bulk_slots: Arc::new(Semaphore::new(4)),
            iroh_endpoint: AsyncMutex::new(None),
            ended_links: Mutex::new(HashMap::new()),
            enabled: AtomicBool::new(false),
        })
    }

    pub fn home_identity(&self) -> Result<IdentityKey, InvalidKey> {
        if let Some(cached) = self.identity_cache.lock().clone() {
            return Ok(cached);
        }
        let loaded = identity::load_or_create_home_key(&self.data_dir, &self.db)?;
        *self.identity_cache.lock() = Some(loaded.clone());
        Ok(loaded)
    }

    /// Configure the home-wide bulk transfer governor for the active Iroh endpoint.
    pub fn configure_relays(&self, custom: bool) {
        *self.custom_relays.lock() = custom;
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Lazily bind the home endpoint, retaining the home identity across server restarts.
    pub async fn start_iroh(
        self: &Arc<Self>,
        relays: Option<Vec<String>>,
    ) -> anyhow::Result<iroh::EndpointId> {
        let mut endpoint = self.iroh_endpoint.lock().await;
        if let Some(endpoint) = endpoint.as_ref() {
            return Ok(endpoint.id());
        }
        let identity = self.home_identity()?;
        let bound = crate::machine::iroh::listen(self, &identity, relays).await?;
        let id = bound.id();
        *endpoint = Some(bound);
        Ok(id)
    }

    /// Chunk size for a transfer whose endpoint paths are evaluated at call time.
    pub fn transfer_chunk_bytes(&self, source: Option<&str>, target: Option<&str>) -> usize {
        let relayed = [source, target].into_iter().flatten().any(|id| {
            self.get(id)
                .ok()
                .and_then(|machine| machine.describe())
                .is_some_and(|info| {
                    info.kind == crate::machine::frames::ConnectionKind::Iroh
                        && info.path == Some(crate::machine::frames::ConnectionPath::Relayed)
                })
        });
        relay_policy(relayed, *self.custom_relays.lock()).chunk_bytes
    }

    /// Acquire the home-wide relay bulk-write slots, or return immediately on direct paths.
    pub async fn bulk_write_permit(
        &self,
        source: Option<&str>,
        target: Option<&str>,
    ) -> Result<Option<OwnedSemaphorePermit>, tokio::sync::AcquireError> {
        let relayed = [source, target].into_iter().flatten().any(|id| {
            self.get(id)
                .ok()
                .and_then(|machine| machine.describe())
                .is_some_and(|info| {
                    info.kind == crate::machine::frames::ConnectionKind::Iroh
                        && info.path == Some(crate::machine::frames::ConnectionPath::Relayed)
                })
        });
        if !relayed {
            return Ok(None);
        }
        let permits = 4 / relay_policy(relayed, *self.custom_relays.lock())
            .permits
            .expect("relayed paths use relay permits");
        self.bulk_slots
            .clone()
            .acquire_many_owned(permits)
            .await
            .map(Some)
    }

    pub(super) fn kv_key(id: &str) -> String {
        format!("{KV_PREFIX}{id}")
    }

    pub(super) fn secret_digest(secret: &[u8]) -> String {
        let d = digest(&SHA256, secret);
        URL_SAFE_NO_PAD.encode(d.as_ref())
    }

    pub(super) fn random_token() -> String {
        let mut buf = [0u8; SEED_BYTES];
        rand::rng().fill_bytes(&mut buf);
        URL_SAFE_NO_PAD.encode(buf)
    }
}

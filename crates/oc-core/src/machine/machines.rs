//! Paired worker registry, invites, and peer orchestration (`packages/core/src/machine/machines.ts`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use oc_storage::Database;
use parking_lot::Mutex;
use rand::RngCore;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore};

use super::driver::{ConnectionInput, MachineDriver, MachineError, PeerCommand};
use super::frames::{Carrier, ConnectionInfo, LinkError};
use super::identity::{self, IdentityKey, InvalidKey, KEY_BYTES, SEED_BYTES};
use super::join::{self, JoinValue, Reach};
use super::link::{self, FixedKeys};

pub const INVITE_TTL_MS: i64 = 5 * 60 * 1000;
const PEER_CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayPolicy {
    pub chunk_bytes: usize,
    pub permits: Option<u32>,
}

pub fn relay_policy(relayed: bool, custom: bool) -> RelayPolicy {
    match (relayed, custom) {
        (false, _) => RelayPolicy {
            chunk_bytes: 4 * 1024 * 1024,
            permits: None,
        },
        (true, true) => RelayPolicy {
            chunk_bytes: 256 * 1024,
            permits: Some(4),
        },
        (true, false) => RelayPolicy {
            chunk_bytes: 64 * 1024,
            permits: Some(1),
        },
    }
}
const KV_PREFIX: &str = "machine.record:";

pub fn is_valid_machine_name(name: &str) -> bool {
    if name == "local" || name.len() < 2 || name.len() > 63 {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineInfo {
    pub id: String,
    pub online: bool,
    pub paired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<ConnectionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineInvite {
    pub name: String,
    pub join: String,
    pub expires: i64,
    pub reach: Vec<Reach>,
}

#[derive(Debug, Error)]
pub enum MachinesError {
    #[error("Invalid machine name: {name}")]
    InvalidName { name: String },
    #[error("Machine {machine} already exists")]
    AlreadyExists { machine: String },
    #[error("Machine {machine} not found")]
    NotFound { machine: String },
    #[error("Machine {machine} is already paired")]
    AlreadyPaired { machine: String },
    #[error("The join invitation is invalid or expired")]
    InvalidJoin,
    #[error("Unknown machine key")]
    UnknownKey,
    #[error("{0}")]
    InvalidKey(#[from] InvalidKey),
    #[error("{0}")]
    Machine(#[from] MachineError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredMachine {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    time_created: i64,
}

#[derive(Debug, Clone)]
struct Invitation {
    hash: String,
    expires: i64,
    replace: bool,
}

#[derive(Clone)]
struct ForwardEntry {
    from: Arc<MachineDriver>,
    to: Arc<MachineDriver>,
    token: String,
}

struct GrantCleanup {
    from: Arc<MachineDriver>,
    to: Arc<MachineDriver>,
    token: String,
    armed: bool,
}

impl GrantCleanup {
    fn new(from: Arc<MachineDriver>, to: Arc<MachineDriver>, token: String) -> Self {
        Self {
            from,
            to,
            token,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GrantCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let from = self.from.clone();
        let to = self.to.clone();
        let token = self.token.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(PEER_CLOSE_WAIT, async {
                    tokio::join!(
                        from.peer(PeerCommand::Revoke {
                            token: token.clone()
                        }),
                        to.peer(PeerCommand::Revoke { token }),
                    )
                })
                .await;
            });
        }
    }
}

pub struct Machines {
    db: Database,
    data_dir: PathBuf,
    instances: Mutex<HashMap<String, Arc<MachineDriver>>>,
    keys: Mutex<HashMap<String, String>>,
    invitations: Mutex<HashMap<String, Invitation>>,
    links: Mutex<HashMap<String, String>>,
    forwards: Mutex<HashMap<String, ForwardEntry>>,
    linking: AsyncMutex<()>,
    identity_cache: Mutex<Option<IdentityKey>>,
    custom_relays: Mutex<bool>,
    bulk_slots: Arc<Semaphore>,
    iroh_endpoint: AsyncMutex<Option<iroh::Endpoint>>,
    ended_links: Mutex<HashMap<String, Vec<String>>>,
    enabled: AtomicBool,
}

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
        let bound = super::iroh::listen(self, &identity, relays).await?;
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
                    info.kind == super::frames::ConnectionKind::Iroh
                        && info.path == Some(super::frames::ConnectionPath::Relayed)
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
                    info.kind == super::frames::ConnectionKind::Iroh
                        && info.path == Some(super::frames::ConnectionPath::Relayed)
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

    fn kv_key(id: &str) -> String {
        format!("{KV_PREFIX}{id}")
    }

    fn secret_digest(secret: &[u8]) -> String {
        let d = digest(&SHA256, secret);
        URL_SAFE_NO_PAD.encode(d.as_ref())
    }

    fn random_token() -> String {
        let mut buf = [0u8; SEED_BYTES];
        rand::rng().fill_bytes(&mut buf);
        URL_SAFE_NO_PAD.encode(buf)
    }

    pub fn add(&self, name: &str) -> Result<String, MachinesError> {
        if !is_valid_machine_name(name) {
            return Err(MachinesError::InvalidName {
                name: name.to_string(),
            });
        }
        let id = name.to_string();
        let mut instances = self.instances.lock();
        if instances.contains_key(&id) {
            return Err(MachinesError::AlreadyExists { machine: id });
        }
        let key = Self::kv_key(&id);
        let now = oc_schema::id::now_ms() as i64;
        if let Ok(Some(val)) = self.db.kv_get(&key)
            && let Ok(rec) = serde_json::from_value::<StoredMachine>(val)
        {
            instances.insert(rec.id.clone(), MachineDriver::new(rec.id.clone()));
            if let Some(k) = rec.key {
                self.keys.lock().insert(rec.id, k);
            }
            return Err(MachinesError::AlreadyExists { machine: id });
        }
        let stored = StoredMachine {
            id: id.clone(),
            key: None,
            time_created: now,
        };
        let _ = self.db.kv_set(
            &key,
            &serde_json::to_value(&stored)
                .expect("serializing a plain derived type to JSON cannot fail"),
        );
        instances.insert(id.clone(), MachineDriver::new(id.clone()));
        Ok(id)
    }

    pub fn remove(&self, id: &str) -> bool {
        let machine = {
            let mut instances = self.instances.lock();
            let Some(machine) = instances.remove(id) else {
                return false;
            };
            self.invitations.lock().remove(id);
            self.keys.lock().remove(id);
            let _ = self.db.kv_remove(&Self::kv_key(id));
            machine
        };
        let mut ended = Vec::new();
        {
            let mut links = self.links.lock();
            links.retain(|pair, link| {
                let Some((left, right)) = pair.split_once(' ') else {
                    return true;
                };
                if left != id && right != id {
                    return true;
                }
                let survivor = if left == id { right } else { left };
                ended.push((survivor.to_string(), link.clone()));
                false
            });
        }
        for (survivor, link) in ended {
            self.ended_links
                .lock()
                .entry(survivor.clone())
                .or_default()
                .push(link.clone());
            if let Some(driver) = self.instances.lock().get(&survivor).cloned() {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(
                        PEER_CLOSE_WAIT,
                        driver.peer(PeerCommand::Close { link }),
                    )
                    .await;
                });
            }
        }
        let grants = {
            let mut forwards = self.forwards.lock();
            let ids: Vec<_> = forwards
                .iter()
                .filter_map(|(forward_id, f)| {
                    (f.from.id() == id || f.to.id() == id).then_some(forward_id.clone())
                })
                .collect();
            ids.into_iter()
                .filter_map(|forward_id| forwards.remove(&forward_id))
                .collect::<Vec<_>>()
        };
        for forward in grants {
            let from = forward.from;
            let to = forward.to;
            let token = forward.token;
            tokio::spawn(async move {
                let _ = tokio::time::timeout(PEER_CLOSE_WAIT, async {
                    tokio::join!(
                        from.peer(PeerCommand::Revoke {
                            token: token.clone()
                        }),
                        to.peer(PeerCommand::Revoke { token }),
                    )
                })
                .await;
            });
        }
        machine.close(
            &MachinesError::NotFound {
                machine: id.to_string(),
            }
            .to_string(),
        );
        true
    }

    fn end_peer_links(&self, id: &str) {
        let mut ended = Vec::new();
        self.links.lock().retain(|pair, link| {
            let Some((left, right)) = pair.split_once(' ') else {
                return true;
            };
            if left != id && right != id {
                return true;
            }
            ended.push((
                if left == id { right } else { left }.to_string(),
                link.clone(),
            ));
            false
        });
        for (survivor, link) in ended {
            self.ended_links
                .lock()
                .entry(survivor.clone())
                .or_default()
                .push(link.clone());
            if let Some(driver) = self.instances.lock().get(&survivor).cloned() {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(
                        PEER_CLOSE_WAIT,
                        driver.peer(PeerCommand::Close { link }),
                    )
                    .await;
                });
            }
        }
    }

    fn revoke_machine_forwards(&self, id: &str) {
        let grants = {
            let mut forwards = self.forwards.lock();
            let ids: Vec<_> = forwards
                .iter()
                .filter_map(|(forward_id, f)| {
                    (f.from.id() == id || f.to.id() == id).then_some(forward_id.clone())
                })
                .collect();
            ids.into_iter()
                .filter_map(|forward_id| forwards.remove(&forward_id))
                .collect::<Vec<_>>()
        };
        for forward in grants {
            drop(GrantCleanup::new(forward.from, forward.to, forward.token));
        }
    }

    fn forget_ended_link(&self, machine: &str, link: &str) {
        let mut ended = self.ended_links.lock();
        if let Some(links) = ended.get_mut(machine) {
            links.retain(|pending| pending != link);
            if links.is_empty() {
                ended.remove(machine);
            }
        }
    }

    pub fn list(&self) -> Vec<MachineInfo> {
        let keys = self.keys.lock();
        let mut items: Vec<(String, Arc<MachineDriver>)> = self
            .instances
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items
            .into_iter()
            .map(|(id, machine)| {
                let paired = keys.contains_key(&id);
                if let Some(hello) = machine.hello() {
                    MachineInfo {
                        id,
                        online: true,
                        paired,
                        os: Some(hello.os),
                        arch: Some(hello.arch),
                        connection: machine.describe(),
                    }
                } else {
                    MachineInfo {
                        id,
                        online: false,
                        paired,
                        os: None,
                        arch: None,
                        connection: None,
                    }
                }
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Result<Arc<MachineDriver>, MachinesError> {
        self.instances
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| MachinesError::NotFound {
                machine: id.to_string(),
            })
    }

    pub fn home(&self, id: &str) -> Result<String, MachinesError> {
        let machine = self.get(id)?;
        let hello = machine.hello().ok_or_else(|| MachineError::NotSent {
            machine: id.to_string(),
        })?;
        Ok(hello.home)
    }

    /// `Machines.update`: asks a machine's worker to update itself.
    pub async fn update(
        &self,
        id: &str,
        version: Option<String>,
        mode: Option<crate::machine::wire::UpdateMode>,
    ) -> Result<crate::machine::driver::UpdateResult, MachinesError> {
        let machine = self.get(id)?;
        machine
            .update(version, mode)
            .await
            .map_err(MachinesError::Machine)
    }

    pub async fn connect(&self, id: &str, conn: ConnectionInput) -> Result<(), MachinesError> {
        let machine = self.get(id)?;
        if let Some(peer_key) = conn.peer_key {
            match self.identify(&peer_key) {
                Ok(found) if found == id => {}
                _ => return Err(MachinesError::UnknownKey),
            }
        }
        let pump = machine.attach(conn);
        let ended = self.ended_links.lock().get(id).cloned().unwrap_or_default();
        let pump = tokio::spawn(pump);
        for link in ended {
            if matches!(
                tokio::time::timeout(
                    PEER_CLOSE_WAIT,
                    machine.peer(PeerCommand::Close { link: link.clone() }),
                )
                .await,
                Ok(Ok(()))
            ) {
                self.forget_ended_link(id, &link);
            }
        }
        let _ = pump.await;
        Ok(())
    }

    pub fn invite(
        &self,
        id: &str,
        reach: Vec<Reach>,
        replace: bool,
    ) -> Result<MachineInvite, MachinesError> {
        let home_key = self.home_identity()?.public_key;
        let now = oc_schema::id::now_ms() as i64;
        if !self.instances.lock().contains_key(id) {
            return Err(MachinesError::NotFound {
                machine: id.to_string(),
            });
        }
        if self.keys.lock().contains_key(id) && !replace {
            return Err(MachinesError::AlreadyPaired {
                machine: id.to_string(),
            });
        }
        let mut secret = [0u8; SEED_BYTES];
        rand::rng().fill_bytes(&mut secret);
        let expires = now + INVITE_TTL_MS;
        self.invitations.lock().insert(
            id.to_string(),
            Invitation {
                hash: Self::secret_digest(&secret),
                expires,
                replace,
            },
        );
        let join = join::encode(&JoinValue {
            home: home_key,
            secret,
            expires,
            reach: reach.clone(),
        });
        Ok(MachineInvite {
            name: id.to_string(),
            join,
            expires,
            reach,
        })
    }

    pub fn join(&self, secret: &[u8], key: &[u8]) -> Result<String, MachinesError> {
        if key.len() != KEY_BYTES {
            return Err(MachinesError::InvalidJoin);
        }
        let hash = Self::secret_digest(secret);
        let candidate = {
            let invitations = self.invitations.lock();
            invitations
                .iter()
                .find(|(_, inv)| inv.hash == hash)
                .map(|(id, _)| id.clone())
        };
        let Some(id) = candidate else {
            return Err(MachinesError::InvalidJoin);
        };

        let encoded_key = URL_SAFE_NO_PAD.encode(key);
        let invitation = {
            let mut invitations = self.invitations.lock();
            let Some(inv) = invitations.get(&id).cloned() else {
                return Err(MachinesError::InvalidJoin);
            };
            if inv.hash != hash {
                return Err(MachinesError::InvalidJoin);
            }
            // Spent on first try, valid or not.
            invitations.remove(&id);
            inv
        };

        let now = oc_schema::id::now_ms() as i64;
        if now >= invitation.expires {
            return Err(MachinesError::InvalidJoin);
        }

        let mut keys = self.keys.lock();
        if keys.contains_key(&id) && !invitation.replace {
            return Err(MachinesError::InvalidJoin);
        }
        let replaced = keys.get(&id).is_some_and(|old| old != &encoded_key);
        if keys
            .iter()
            .any(|(other, stored)| stored == &encoded_key && other != &id)
        {
            return Err(MachinesError::InvalidJoin);
        }
        if !self.instances.lock().contains_key(&id) {
            return Err(MachinesError::InvalidJoin);
        }

        let kv_key = Self::kv_key(&id);
        let existing_created = self
            .db
            .kv_get(&kv_key)
            .ok()
            .flatten()
            .and_then(|v| v.get("time_created").and_then(|t| t.as_i64()))
            .unwrap_or(now);
        let stored = StoredMachine {
            id: id.clone(),
            key: Some(encoded_key.clone()),
            time_created: existing_created,
        };
        let _ = self.db.kv_set(
            &kv_key,
            &serde_json::to_value(&stored)
                .expect("serializing a plain derived type to JSON cannot fail"),
        );
        keys.insert(id.clone(), encoded_key);
        drop(keys);
        if replaced {
            if let Some(machine) = self.instances.lock().get(&id).cloned() {
                machine.close("machine pairing was replaced");
            }
            self.end_peer_links(&id);
            self.revoke_machine_forwards(&id);
        }
        Ok(id)
    }

    pub fn identify(&self, key: &[u8]) -> Result<String, MachinesError> {
        let encoded = URL_SAFE_NO_PAD.encode(key);
        self.keys
            .lock()
            .iter()
            .find(|(_, stored)| stored.as_str() == encoded)
            .map(|(id, _)| id.clone())
            .ok_or(MachinesError::UnknownKey)
    }

    /// Serves a carrier (such as a WebSocket or direct transport) using Noise XX authentication.
    pub async fn serve_carrier(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
    ) -> Result<String, LinkError> {
        self.serve_carrier_inner(carrier, fixed, None).await
    }

    pub async fn serve_carrier_with_ready(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
        ready: tokio::sync::oneshot::Sender<()>,
    ) -> Result<String, LinkError> {
        self.serve_carrier_inner(carrier, fixed, Some(ready)).await
    }

    async fn serve_carrier_inner(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
        ready: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<String, LinkError> {
        let identity = self.home_identity().map_err(|_| LinkError::Refused)?;
        let this = self.clone();
        let served = link::serve_with(
            carrier,
            &identity,
            move |peer| {
                let this = this.clone();
                async move {
                    if let Ok(id) = this.identify(&peer.key) {
                        return Ok(id);
                    }
                    if peer.has_secret
                        && let Ok(id) = this.join(&peer.secret, &peer.key)
                    {
                        return Ok(id);
                    }
                    Err(LinkError::Refused)
                }
            },
            fixed,
        )
        .await?;

        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        let machine_id = served.machine.clone();
        let describe = served.carrier.describe();
        let _ = self
            .connect(
                &machine_id,
                ConnectionInput {
                    hello: served.hello,
                    peer_key: Some(served.peer_key),
                    describe,
                    send: served.send,
                    messages: served.messages,
                },
            )
            .await;
        Ok(machine_id)
    }

    fn paired(&self, id: &str) -> Result<(Arc<MachineDriver>, String), MachinesError> {
        let machine = self.get(id)?;
        let key = self
            .keys
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| MachineError::PeerFailed {
                machine: id.to_string(),
                reason: "not paired".to_string(),
            })?;
        Ok((machine, key))
    }

    async fn ensure_peer_link(
        &self,
        from_id: &str,
        to_id: &str,
    ) -> Result<(String, Arc<MachineDriver>, Arc<MachineDriver>), MachinesError> {
        if from_id == to_id {
            return Err(MachineError::PeerFailed {
                machine: from_id.to_string(),
                reason: "both ends are on the same machine".to_string(),
            }
            .into());
        }
        let (from_drv, from_key) = self.paired(from_id)?;
        let (to_drv, to_key) = self.paired(to_id)?;
        let pair = if from_id < to_id {
            format!("{from_id} {to_id}")
        } else {
            format!("{to_id} {from_id}")
        };

        let _guard = self.linking.lock().await;
        let current = self.links.lock().get(&pair).cloned();
        if let Some(cur) = current.as_ref()
            && from_drv.links().contains(cur)
            && to_drv.links().contains(cur)
        {
            return Ok((cur.clone(), from_drv, to_drv));
        }
        if let Some(cur) = current {
            let _ = from_drv
                .peer(PeerCommand::Close { link: cur.clone() })
                .await;
            let _ = to_drv.peer(PeerCommand::Close { link: cur }).await;
            self.links.lock().remove(&pair);
        }

        let next = uuid::Uuid::new_v4().to_string();
        let (r1, r2) = tokio::join!(
            to_drv.peer(PeerCommand::Accept {
                link: next.clone(),
                key: from_key,
            }),
            from_drv.peer(PeerCommand::Connect {
                link: next.clone(),
                key: to_key,
            })
        );
        if let Err(err) = r1.and(r2) {
            let _ = from_drv
                .peer(PeerCommand::Close { link: next.clone() })
                .await;
            let _ = to_drv.peer(PeerCommand::Close { link: next }).await;
            return Err(err.into());
        }
        self.links.lock().insert(pair, next.clone());
        Ok((next, from_drv, to_drv))
    }

    pub async fn copy(
        &self,
        from_machine: &str,
        from_path: &str,
        to_machine: &str,
        to_path: &str,
    ) -> Result<(), MachinesError> {
        let (link_id, from_drv, to_drv) = self.ensure_peer_link(from_machine, to_machine).await?;
        let grant = Self::random_token();
        let mut cleanup = GrantCleanup::new(from_drv.clone(), to_drv.clone(), grant.clone());
        let (r_to, r_from) = tokio::join!(
            to_drv.peer(PeerCommand::Receive {
                link: link_id.clone(),
                token: grant.clone(),
                path: to_path.to_string(),
            }),
            from_drv.peer(PeerCommand::Send {
                link: link_id,
                token: grant.clone(),
                path: from_path.to_string(),
            })
        );
        if let Err(err) = r_to.and(r_from) {
            return Err(err.into());
        }
        cleanup.disarm();
        Ok(())
    }

    pub async fn forward(
        &self,
        from_machine: &str,
        from_port: u16,
        to_machine: &str,
        to_port: u16,
    ) -> Result<String, MachinesError> {
        let (link_id, from_drv, to_drv) = self.ensure_peer_link(from_machine, to_machine).await?;
        let grant = Self::random_token();
        let mut cleanup = GrantCleanup::new(from_drv.clone(), to_drv.clone(), grant.clone());
        to_drv
            .peer(PeerCommand::Allow {
                link: link_id.clone(),
                token: grant.clone(),
                port: to_port,
            })
            .await?;
        from_drv
            .peer(PeerCommand::Forward {
                link: link_id,
                token: grant.clone(),
                port: from_port,
            })
            .await?;
        let id = uuid::Uuid::new_v4().to_string();
        self.forwards.lock().insert(
            id.clone(),
            ForwardEntry {
                from: from_drv,
                to: to_drv,
                token: grant,
            },
        );
        cleanup.disarm();
        Ok(id)
    }

    pub async fn unforward(&self, id: &str) -> bool {
        let entry = self.forwards.lock().remove(id);
        let Some(entry) = entry else {
            return false;
        };
        let mut cleanup =
            GrantCleanup::new(entry.from.clone(), entry.to.clone(), entry.token.clone());
        let revoked = tokio::time::timeout(PEER_CLOSE_WAIT, async {
            tokio::join!(
                entry.from.peer(PeerCommand::Revoke {
                    token: entry.token.clone()
                }),
                entry.to.peer(PeerCommand::Revoke { token: entry.token }),
            )
        })
        .await;
        if revoked
            .as_ref()
            .is_ok_and(|(from, to)| from.is_ok() && to.is_ok())
        {
            cleanup.disarm();
        }
        true
    }
}

#[cfg(test)]
mod relay_policy_tests {
    use super::*;

    #[test]
    fn relay_policy_matches_direct_public_and_custom_paths() {
        assert_eq!(
            relay_policy(false, false),
            RelayPolicy {
                chunk_bytes: 4 * 1024 * 1024,
                permits: None
            }
        );
        assert_eq!(
            relay_policy(true, false),
            RelayPolicy {
                chunk_bytes: 64 * 1024,
                permits: Some(1)
            }
        );
        assert_eq!(
            relay_policy(true, true),
            RelayPolicy {
                chunk_bytes: 256 * 1024,
                permits: Some(4)
            }
        );
    }

    #[tokio::test]
    async fn removing_machine_records_peer_close_for_surviving_worker() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let machines = Machines::new(db, dir.path());
        machines.add("alpha").unwrap();
        machines.add("beta").unwrap();
        machines
            .links
            .lock()
            .insert("alpha beta".into(), "peer-link".into());

        assert!(machines.remove("alpha"));
        assert!(!machines.links.lock().contains_key("alpha beta"));
        assert_eq!(
            machines.ended_links.lock().get("beta").cloned(),
            Some(vec!["peer-link".into()])
        );
    }

    #[tokio::test]
    async fn replacing_pairing_ends_old_peer_links_and_forgets_old_key() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let machines = Machines::new(db, dir.path());
        machines.add("alpha").unwrap();
        machines.add("beta").unwrap();
        let old_key = super::super::identity::IdentityKey::generate();
        let beta_key = super::super::identity::IdentityKey::generate();
        let alpha_invite = machines.invite("alpha", vec![], false).unwrap();
        let alpha_join = super::super::join::decode(&alpha_invite.join).unwrap();
        machines
            .join(&alpha_join.secret, &old_key.public_key)
            .unwrap();
        let beta_invite = machines.invite("beta", vec![], false).unwrap();
        let beta_join = super::super::join::decode(&beta_invite.join).unwrap();
        machines
            .join(&beta_join.secret, &beta_key.public_key)
            .unwrap();
        machines
            .links
            .lock()
            .insert("alpha beta".into(), "old-peer-link".into());

        let new_key = super::super::identity::IdentityKey::generate();
        let replacement = machines.invite("alpha", vec![], true).unwrap();
        let replacement = super::super::join::decode(&replacement.join).unwrap();
        machines
            .join(&replacement.secret, &new_key.public_key)
            .unwrap();

        assert!(machines.identify(&old_key.public_key).is_err());
        assert_eq!(machines.identify(&new_key.public_key).unwrap(), "alpha");
        assert!(!machines.links.lock().contains_key("alpha beta"));
        assert_eq!(
            machines.ended_links.lock().get("beta").cloned(),
            Some(vec!["old-peer-link".into()])
        );
    }
}

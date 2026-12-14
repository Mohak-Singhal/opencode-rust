//! Paired worker registry, invites, and peer orchestration (`packages/core/src/machine/machines.ts`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use oc_storage::Database;
use parking_lot::Mutex;
use rand::RngCore;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex as AsyncMutex;

use super::driver::{ConnectionInput, MachineDriver, MachineError, PeerCommand};
use super::frames::{Carrier, ConnectionInfo, LinkError};
use super::identity::{self, IdentityKey, InvalidKey, KEY_BYTES, SEED_BYTES};
use super::join::{self, JoinValue, Reach};
use super::link::{self, FixedKeys};

pub const INVITE_TTL_MS: i64 = 5 * 60 * 1000;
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
        machine.close(
            &MachinesError::NotFound {
                machine: id.to_string(),
            }
            .to_string(),
        );
        true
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
        machine.connect(conn).await;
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

        let machine_id = served.machine.clone();
        let describe = served.carrier.describe();
        let _ = self
            .connect(
                &machine_id,
                ConnectionInput {
                    hello: served.hello,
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
            if matches!(err, MachineError::PeerFailed { .. }) {
                let _ = to_drv.peer(PeerCommand::Revoke { token: grant }).await;
            }
            return Err(err.into());
        }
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
        to_drv
            .peer(PeerCommand::Allow {
                link: link_id.clone(),
                token: grant.clone(),
                port: to_port,
            })
            .await?;
        if let Err(err) = from_drv
            .peer(PeerCommand::Forward {
                link: link_id,
                token: grant.clone(),
                port: from_port,
            })
            .await
        {
            if matches!(err, MachineError::PeerFailed { .. }) {
                let _ = to_drv.peer(PeerCommand::Revoke { token: grant }).await;
            }
            return Err(err.into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.forwards.lock().insert(
            id.clone(),
            ForwardEntry {
                from: from_drv,
                to: to_drv,
                token: grant,
            },
        );
        Ok(id)
    }

    pub async fn unforward(&self, id: &str) -> bool {
        let entry = self.forwards.lock().remove(id);
        let Some(entry) = entry else {
            return false;
        };
        let _ = tokio::join!(
            entry.from.peer(PeerCommand::Revoke {
                token: entry.token.clone()
            }),
            entry.to.peer(PeerCommand::Revoke { token: entry.token })
        );
        true
    }
}

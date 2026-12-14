//! Database-backed credential storage (`DbCredentials`) and the KV catalog cache.

use std::sync::Arc;

use async_trait::async_trait;
use oc_ai::catalog;
use oc_ai::catalog::CatalogCache;
use oc_ai::credentials::store::{
    CreateCredential, CredentialEvent, CredentialUpdate, Row, plan_create, replacement, selected,
};
use oc_ai::credentials::{Credential, CredentialStore};
use oc_storage::Database;
use rusqlite::params;
use serde_json::Value;

use super::{CredentialObserver, CredentialPreparer, DbCredentials, KvCatalogCache};
use crate::bus::Bus;

impl DbCredentials {
    pub fn new(db: Database, bus: Bus) -> Arc<Self> {
        Arc::new(DbCredentials {
            db,
            bus,
            observers: parking_lot::RwLock::new(Vec::new()),
            preparers: parking_lot::RwLock::new(Vec::new()),
        })
    }

    /// Runs `preparer` before every credential operation that will publish an event changes the stored rows, so
    /// observers can record what the state was (upstream's States hold the value they last announced).
    pub fn prepare(&self, preparer: CredentialPreparer) {
        self.preparers.write().push(preparer);
    }

    pub(super) async fn before_change(&self) {
        let preparers = self.preparers.read().clone();
        for preparer in preparers {
            preparer().await;
        }
    }

    /// Runs `observer` for every credential event once it is published, before the operation publishes its next
    /// event or returns. Upstream's bus resumes type subscribers inline, so what the Provider State and the policy
    /// plugin publish for `credential.updated` comes before `credential.switched` (`bus.ts` `notify`).
    pub fn observe(&self, observer: CredentialObserver) {
        self.observers.write().push(observer);
    }

    pub(super) fn rows(&self) -> anyhow::Result<Vec<Row>> {
        Self::rows_of(&self.db)
    }

    pub(super) fn rows_of(db: &Database) -> anyhow::Result<Vec<Row>> {
        db.with(|c| {
            let mut s = c.prepare("SELECT id, integration_id, label, value, active, time_created, time_updated FROM credential")?;
            let r = s
                .query_map([], |r| {
                    let value: String = r.get(3)?;
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?, value, r.get::<_, Option<bool>>(4)?, r.get::<_, i64>(5)?, r.get::<_, i64>(6)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(r.into_iter()
                .filter_map(|(id, integration_id, label, value, active, time_created, time_updated)| {
                    Some(Row { id, integration_id, label, value: serde_json::from_str(&value).ok()?, active, time_created, time_updated })
                })
                .collect())
        })
    }

    /// Every stored credential in list order (`Credential.all`), read synchronously.
    pub fn all_of(db: &Database) -> anyhow::Result<Vec<Credential>> {
        Ok(Self::sorted(Self::rows_of(db)?))
    }

    pub(super) fn sorted(mut rows: Vec<Row>) -> Vec<Credential> {
        rows.sort_by(oc_ai::credentials::store::list_order);
        rows.iter().filter_map(Row::credential).collect()
    }

    pub(super) fn publish(&self, e: CredentialEvent) {
        let data = match &e {
            CredentialEvent::Updated {
                integration_id,
                credential_id,
            } => {
                serde_json::json!({"integrationID": integration_id, "credentialID": credential_id})
            }
            CredentialEvent::Switched {
                integration_id,
                credential_id,
            } => {
                serde_json::json!({"integrationID": integration_id, "credentialID": credential_id})
            }
        };
        self.bus.publish(e.event_type(), data, None);
    }

    /// Publishes `e`, then runs the observers in registration order.
    pub(super) async fn emit(&self, e: CredentialEvent) {
        self.publish(e.clone());
        let observers = self.observers.read().clone();
        for observer in observers {
            observer(e.clone()).await;
        }
    }
}

#[async_trait]
impl CredentialStore for DbCredentials {
    async fn all(&self) -> anyhow::Result<Vec<Credential>> {
        Ok(Self::sorted(self.rows()?))
    }

    async fn list(&self, integration_id: &str) -> anyhow::Result<Vec<Credential>> {
        Ok(Self::sorted(
            self.rows()?
                .into_iter()
                .filter(|r| r.integration_id.as_deref() == Some(integration_id))
                .collect(),
        ))
    }

    async fn get(&self, id: &str) -> anyhow::Result<Option<Credential>> {
        Ok(self
            .rows()?
            .iter()
            .find(|r| r.id == id)
            .and_then(Row::credential))
    }

    async fn create(&self, input: CreateCredential) -> anyhow::Result<Credential> {
        let now = oc_schema::id::now_ms() as i64;
        let id = input.id.unwrap_or_else(oc_schema::id::credential);
        let label = input.label.unwrap_or_else(|| "default".into());
        let existing: Vec<Row> = self
            .rows()?
            .into_iter()
            .filter(|r| r.integration_id.as_deref() == Some(input.integration_id.as_str()))
            .collect();
        let plan = plan_create(&existing, input.activate);
        let value = serde_json::to_string(&input.value)?;
        self.before_change().await;
        self.db.transaction(|c| {
            if plan.activate {
                c.execute("UPDATE credential SET active = 0 WHERE integration_id = ?", [&input.integration_id])?;
            } else if let Some(pin) = &plan.pin {
                c.execute("UPDATE credential SET active = 1 WHERE id = ?", [pin])?;
            }
            c.execute(
                "INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![id, input.integration_id, label, value, plan.activate, now, now],
            )?;
            Ok(())
        })?;
        self.emit(CredentialEvent::Updated {
            integration_id: input.integration_id.clone(),
            credential_id: id.clone(),
        })
        .await;
        if plan.activate {
            self.emit(CredentialEvent::Switched {
                integration_id: input.integration_id.clone(),
                credential_id: Some(id.clone()),
            })
            .await;
        }
        Ok(Credential {
            id,
            integration_id: input.integration_id,
            label,
            value: input.value,
            active: Some(plan.activate),
        })
    }

    async fn activate(&self, id: &str) -> anyhow::Result<()> {
        let rows = self.rows()?;
        let Some(integration) = rows
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.integration_id.clone())
        else {
            return Ok(());
        };
        let current = selected(
            rows.iter()
                .filter(|r| r.integration_id.as_deref() == Some(&integration)),
        )
        .map(|r| r.id.clone());
        if current.as_deref() == Some(id) {
            return Ok(());
        }
        self.before_change().await;
        self.db.with(|c| {
            c.execute(
                "UPDATE credential SET active = (id = ?) WHERE integration_id = ?",
                params![id, integration],
            )
        })?;
        self.emit(CredentialEvent::Switched {
            integration_id: integration,
            credential_id: Some(id.into()),
        })
        .await;
        Ok(())
    }

    async fn update(&self, id: &str, update: CredentialUpdate) -> anyhow::Result<()> {
        if update.label.is_none() && update.value.is_none() {
            return Ok(());
        }
        let rows = self.rows()?;
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            return Ok(());
        };
        if row.integration_id.is_none()
            || (update.label.as_deref() == Some(row.label.as_str()) && update.value.is_none())
        {
            return Ok(());
        }
        let changed = update.label.as_ref().is_some_and(|l| *l != row.label);
        if changed {
            self.before_change().await;
        }
        let label = update.label.clone().unwrap_or_else(|| row.label.clone());
        let value = match &update.value {
            Some(v) => serde_json::to_string(v)?,
            None => serde_json::to_string(&row.value)?,
        };
        self.db.with(|c| {
            c.execute(
                "UPDATE credential SET label = ?, value = ?, time_updated = ? WHERE id = ?",
                params![label, value, oc_schema::id::now_ms() as i64, id],
            )
        })?;
        if changed && let Some(integration_id) = row.integration_id.clone() {
            self.emit(CredentialEvent::Updated {
                integration_id,
                credential_id: id.to_string(),
            })
            .await;
        }
        Ok(())
    }

    async fn remove(&self, id: &str) -> anyhow::Result<()> {
        let rows = self.rows()?;
        let Some(row) = rows.iter().find(|r| r.id == id) else {
            return Ok(());
        };
        let integration = row.integration_id.clone();
        let was_selected = integration.as_ref().is_some_and(|i| {
            selected(rows.iter().filter(|r| r.integration_id.as_ref() == Some(i)))
                .is_some_and(|r| r.id == id)
        });
        self.before_change().await;
        // One transaction: the replacement is active before anything observes `credential.updated`.
        let removed_from = integration.clone();
        let switched = self.db.transaction(|c| {
            c.execute("DELETE FROM credential WHERE id = ?", [id])?;
            let (true, Some(integration)) = (was_selected, integration) else {
                return Ok(None);
            };
            let remaining: Vec<Row> = rows
                .into_iter()
                .filter(|r| r.id != id && r.integration_id.as_deref() == Some(&integration))
                .collect();
            let next = replacement(remaining.iter()).map(|r| r.id.clone());
            if let Some(n) = &next {
                c.execute(
                    "UPDATE credential SET active = (id = ?) WHERE integration_id = ?",
                    params![n, integration],
                )?;
            }
            Ok(Some((integration, next)))
        })?;
        // 2.2.7: a removed row without an integration publishes no `credential.updated`.
        if let Some(integration_id) = removed_from {
            self.emit(CredentialEvent::Updated {
                integration_id,
                credential_id: id.to_string(),
            })
            .await;
        }
        if let Some((integration_id, credential_id)) = switched {
            self.emit(CredentialEvent::Switched {
                integration_id,
                credential_id,
            })
            .await;
        }
        Ok(())
    }
}

#[async_trait]
impl CatalogCache for KvCatalogCache {
    async fn get(&self, key: &str) -> Option<Value> {
        self.0.kv_get(key).ok().flatten()
    }

    async fn catalog_text(&self, key: &str) -> catalog::models_dev::CachedCatalogText {
        use catalog::models_dev::CachedCatalogText;
        let Ok(Some(raw)) = self.0.kv_get_raw(key) else {
            return CachedCatalogText::Missing;
        };
        // Shape-check + body extraction without a DOM: serde skips other fields
        // without materialising them. A non-numeric updatedAt, a non-string digest,
        // or a missing/non-string body fails the parse → Invalid (entry dropped),
        // exactly like the previous DOM validation.
        #[derive(serde::Deserialize)]
        struct CatalogEntry {
            #[serde(rename = "updatedAt")]
            _updated_at: f64,
            #[serde(default)]
            _digest: Option<String>,
            body: String,
        }
        match serde_json::from_str::<CatalogEntry>(&raw) {
            Ok(entry) => CachedCatalogText::Text(entry.body),
            Err(_) => CachedCatalogText::Invalid,
        }
    }
    async fn set(&self, key: &str, value: Value) -> Result<(), String> {
        self.0.kv_set(key, &value).map_err(|e| e.to_string())
    }
    async fn remove(&self, key: &str) {
        let _ = self.0.kv_remove(key);
    }
}

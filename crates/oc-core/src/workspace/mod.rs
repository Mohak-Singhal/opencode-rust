//! Managed cloud/remote workspaces and lifecycle (`packages/core/src/workspace.ts`, `workspace/driver.ts`).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use oc_storage::Database;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, broadcast};

use crate::environment::{
    DirEntry, DriverOptions, EnvironmentDriver, EnvironmentError, FileInfo, ReadRange, SpawnOutput,
    SpawnSpec, WorkspaceConnector,
};

const KV_WORKSPACE_PREFIX: &str = "workspace:";
const KV_IDLE_PREFIX: &str = "workspace.idle:";

pub fn is_workspace_id(value: &str) -> bool {
    value.starts_with("wrk_") && value.len() > 4
}

pub fn create_workspace_id() -> String {
    format!("wrk_{}", uuid::Uuid::new_v4().simple())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub id: String,
    pub provider: String,
    pub binding: Value,
    pub created_at: i64,
    pub last_used_at: i64,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WorkspaceError {
    #[error("Workspace {workspace_id} not found")]
    NotFound { workspace_id: String },
    #[error("Workspace driver {provider} is not registered")]
    ProviderNotFound { provider: String },
    #[error(
        "Workspace {workspace_id} already exists with provider {existing_provider}, cannot create with {provider}"
    )]
    CreateConflict {
        workspace_id: String,
        provider: String,
        existing_provider: String,
    },
    #[error("Workspace {workspace_id} provisioning failed: {message}")]
    ProvisionFailed {
        workspace_id: String,
        message: String,
    },
    #[error("Workspace {workspace_id} operation failed: {message}")]
    Failed {
        workspace_id: String,
        message: String,
    },
}

pub type SaveBindingFuture = Pin<Box<dyn Future<Output = Result<(), WorkspaceError>> + Send>>;
pub type SaveBindingFn = Arc<dyn Fn(Value) -> SaveBindingFuture + Send + Sync>;

#[async_trait]
pub trait WorkspaceDriver: Send + Sync {
    fn provider(&self) -> &str;

    async fn create(&self, workspace_id: &str) -> Result<Value, WorkspaceError>;

    async fn connect(
        &self,
        workspace_id: &str,
        binding: Value,
        save_binding: SaveBindingFn,
    ) -> Result<Arc<dyn EnvironmentDriver>, WorkspaceError>;

    async fn suspend_for_idle(
        &self,
        workspace_id: &str,
        binding: Value,
        save_binding: SaveBindingFn,
    ) -> Result<(), WorkspaceError>;

    async fn destroy(
        &self,
        workspace_id: &str,
        binding: Option<Value>,
    ) -> Result<(), WorkspaceError>;
}

#[derive(Default)]
pub struct WorkspaceDriverRegistry {
    drivers: Mutex<HashMap<String, Arc<dyn WorkspaceDriver>>>,
}

impl WorkspaceDriverRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn register(&self, driver: Arc<dyn WorkspaceDriver>) {
        self.drivers
            .lock()
            .insert(driver.provider().to_string(), driver);
    }

    pub fn get(&self, provider: &str) -> Result<Arc<dyn WorkspaceDriver>, WorkspaceError> {
        self.drivers
            .lock()
            .get(provider)
            .cloned()
            .ok_or_else(|| WorkspaceError::ProviderNotFound {
                provider: provider.to_string(),
            })
    }

    pub fn has(&self, provider: &str) -> bool {
        self.drivers.lock().contains_key(provider)
    }
}

pub type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type OnIdleScheduledFn = Arc<dyn Fn(i64) + Send + Sync>;

#[derive(Clone)]
pub struct WorkspacesConfig {
    pub idle_threshold: Duration,
    pub keep_warm: Duration,
    pub now_ms: ClockFn,
    pub on_idle_scheduled: Option<OnIdleScheduledFn>,
}

impl Default for WorkspacesConfig {
    fn default() -> Self {
        let idle = Duration::from_secs(20 * 60);
        Self {
            idle_threshold: idle,
            keep_warm: idle,
            now_ms: Arc::new(|| oc_schema::id::now_ms() as i64),
            on_idle_scheduled: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredWorkspace {
    id: String,
    provider: String,
    binding: Option<Value>,
    created_at: i64,
    last_used_at: i64,
}

struct ActiveConnection {
    driver: Arc<dyn WorkspaceDriver>,
    environment: Arc<dyn EnvironmentDriver>,
    last_activity: Mutex<i64>,
    active: AtomicUsize,
}

struct ActiveGuard<'a> {
    workspaces: &'a Workspaces,
    workspace_id: String,
    connection: Arc<ActiveConnection>,
}

impl<'a> ActiveGuard<'a> {
    async fn release(self) {
        let active = self.connection.active.fetch_sub(1, Ordering::AcqRel) - 1;
        let now = self.workspaces.now_ms();
        *self.connection.last_activity.lock() = now;
        if active > 0 {
            return;
        }
        let lock = self.workspaces.lock_for(&self.workspace_id);
        let _guard = lock.lock().await;
        if self.connection.active.load(Ordering::Acquire) > 0 {
            return;
        }
        let is_current = {
            let conns = self.workspaces.connections.lock();
            conns
                .get(&self.workspace_id)
                .is_some_and(|c| Arc::ptr_eq(c, &self.connection))
        };
        if !is_current {
            return;
        }
        self.workspaces.touch(&self.workspace_id, now);
        let due = now + self.workspaces.idle_threshold_ms();
        let _ = self
            .workspaces
            .db
            .kv_set(&Workspaces::idle_key(&self.workspace_id), &Value::from(due));
        if self.workspaces.keep_warm_ms() == 0 {
            self.workspaces
                .connections
                .lock()
                .remove(&self.workspace_id);
        }
        self.workspaces.schedule_next_idle(false);
    }
}

pub struct Workspaces {
    db: Database,
    registry: Arc<WorkspaceDriverRegistry>,
    config: WorkspacesConfig,
    connections: Mutex<HashMap<String, Arc<ActiveConnection>>>,
    attempts: Mutex<HashMap<String, broadcast::Sender<Result<WorkspaceInfo, WorkspaceError>>>>,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    scheduled_idle_at: Mutex<Option<i64>>,
}

impl Workspaces {
    pub fn new(
        db: Database,
        registry: Arc<WorkspaceDriverRegistry>,
        config: WorkspacesConfig,
    ) -> Arc<Self> {
        let this = Arc::new(Self {
            db,
            registry,
            config,
            connections: Mutex::new(HashMap::new()),
            attempts: Mutex::new(HashMap::new()),
            locks: Mutex::new(HashMap::new()),
            scheduled_idle_at: Mutex::new(None),
        });
        this.schedule_next_idle(false);
        this
    }

    fn ws_key(workspace_id: &str) -> String {
        format!("{KV_WORKSPACE_PREFIX}{workspace_id}")
    }

    fn idle_key(workspace_id: &str) -> String {
        format!("{KV_IDLE_PREFIX}{workspace_id}")
    }

    fn now_ms(&self) -> i64 {
        (self.config.now_ms)()
    }

    fn idle_threshold_ms(&self) -> i64 {
        self.config.idle_threshold.as_millis() as i64
    }

    fn keep_warm_ms(&self) -> i64 {
        self.config.keep_warm.as_millis() as i64
    }

    fn lock_for(&self, workspace_id: &str) -> Arc<AsyncMutex<()>> {
        self.locks
            .lock()
            .entry(workspace_id.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn find(&self, workspace_id: &str) -> Option<StoredWorkspace> {
        self.db
            .kv_get(&Self::ws_key(workspace_id))
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value(v).ok())
    }

    fn save_row(&self, row: &StoredWorkspace) {
        if let Ok(val) = serde_json::to_value(row) {
            let _ = self.db.kv_set(&Self::ws_key(&row.id), &val);
        }
    }

    fn save_binding(&self, workspace_id: &str, binding: Value) -> Result<(), WorkspaceError> {
        let mut row = self
            .find(workspace_id)
            .ok_or_else(|| WorkspaceError::NotFound {
                workspace_id: workspace_id.to_string(),
            })?;
        row.binding = Some(binding);
        self.save_row(&row);
        Ok(())
    }

    fn touch(&self, workspace_id: &str, last_used_at: i64) {
        if let Some(mut row) = self.find(workspace_id) {
            row.last_used_at = last_used_at;
            self.save_row(&row);
        }
    }

    fn read_idle_due(&self, workspace_id: &str) -> Option<i64> {
        self.db
            .kv_get(&Self::idle_key(workspace_id))
            .ok()
            .flatten()
            .and_then(|v| v.as_i64())
    }

    fn list_pending_idle(&self) -> Vec<(String, i64)> {
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let Ok((entries, next)) = self
                .db
                .kv_scan(KV_IDLE_PREFIX, after.as_deref(), Some(1000))
            else {
                break;
            };
            for (key, val) in entries {
                if let Some(id) = key.strip_prefix(KV_IDLE_PREFIX)
                    && is_workspace_id(id)
                    && let Some(due_at) = val.as_i64()
                {
                    out.push((id.to_string(), due_at));
                }
            }
            if next.is_none() {
                break;
            }
            after = next;
        }
        out
    }

    fn schedule_next_idle(&self, force: bool) {
        let Some(callback) = self.config.on_idle_scheduled.as_ref() else {
            return;
        };
        let pending = self.list_pending_idle();
        if pending.is_empty() {
            *self.scheduled_idle_at.lock() = None;
            return;
        }
        let Some(earliest) = pending.iter().map(|(_, due)| *due).min() else {
            return;
        };
        let mut prev = self.scheduled_idle_at.lock();
        if !force && *prev == Some(earliest) {
            return;
        }
        *prev = Some(earliest);
        drop(prev);
        callback(earliest);
    }

    pub async fn create(&self, provider: &str, id: Option<&str>) -> Result<String, WorkspaceError> {
        let workspace_id = id.map(str::to_string).unwrap_or_else(create_workspace_id);
        if let Some(existing) = self.find(&workspace_id) {
            if existing.provider == provider {
                return Ok(workspace_id);
            }
            return Err(WorkspaceError::CreateConflict {
                workspace_id,
                provider: provider.to_string(),
                existing_provider: existing.provider,
            });
        }
        self.registry.get(provider)?;
        let now = self.now_ms();
        let row = StoredWorkspace {
            id: workspace_id.clone(),
            provider: provider.to_string(),
            binding: None,
            created_at: now,
            last_used_at: now,
        };
        self.save_row(&row);
        Ok(workspace_id)
    }

    pub async fn attach(
        &self,
        provider: &str,
        binding: Value,
        id: Option<&str>,
    ) -> Result<String, WorkspaceError> {
        self.registry.get(provider)?;
        let workspace_id = id.map(str::to_string).unwrap_or_else(create_workspace_id);
        let lock = self.lock_for(&workspace_id);
        let _guard = lock.lock().await;
        let now = self.now_ms();
        if let Some(mut existing) = self.find(&workspace_id) {
            if existing.provider != provider {
                return Err(WorkspaceError::CreateConflict {
                    workspace_id,
                    provider: provider.to_string(),
                    existing_provider: existing.provider,
                });
            }
            self.connections.lock().remove(&workspace_id);
            existing.binding = Some(binding);
            existing.last_used_at = now;
            self.save_row(&existing);
            let _ = self.db.kv_remove(&Self::idle_key(&workspace_id));
            self.schedule_next_idle(false);
            return Ok(workspace_id);
        }
        let row = StoredWorkspace {
            id: workspace_id.clone(),
            provider: provider.to_string(),
            binding: Some(binding),
            created_at: now,
            last_used_at: now,
        };
        self.save_row(&row);
        Ok(workspace_id)
    }

    pub async fn provision(
        self: &Arc<Self>,
        workspace_id: &str,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        let mut rx_opt = {
            let attempts = self.attempts.lock();
            attempts.get(workspace_id).map(broadcast::Sender::subscribe)
        };
        if let Some(ref mut rx) = rx_opt {
            return rx.recv().await.map_err(|_| WorkspaceError::Failed {
                workspace_id: workspace_id.to_string(),
                message: "provision channel dropped".into(),
            })?;
        }

        let (tx, mut rx) = broadcast::channel(4);
        self.attempts
            .lock()
            .insert(workspace_id.to_string(), tx.clone());

        let this = self.clone();
        let id = workspace_id.to_string();
        tokio::spawn(async move {
            let lock = this.lock_for(&id);
            let _guard = lock.lock().await;
            let res = async {
                let row = this.find(&id).ok_or_else(|| WorkspaceError::NotFound {
                    workspace_id: id.clone(),
                })?;
                if let Some(binding) = row.binding.clone() {
                    return Ok(WorkspaceInfo {
                        id: row.id,
                        provider: row.provider,
                        binding,
                        created_at: row.created_at,
                        last_used_at: row.last_used_at,
                    });
                }
                let driver = this.registry.get(&row.provider)?;
                let binding = driver.create(&id).await?;
                this.save_binding(&id, binding.clone())?;
                Ok(WorkspaceInfo {
                    id: row.id,
                    provider: row.provider,
                    binding,
                    created_at: row.created_at,
                    last_used_at: row.last_used_at,
                })
            }
            .await;

            {
                let mut attempts = this.attempts.lock();
                if attempts
                    .get(&id)
                    .is_some_and(|existing| existing.same_channel(&tx))
                {
                    attempts.remove(&id);
                }
            }
            let _ = tx.send(res);
        });

        rx.recv().await.map_err(|_| WorkspaceError::Failed {
            workspace_id: workspace_id.to_string(),
            message: "provision channel dropped".into(),
        })?
    }

    async fn open(
        self: &Arc<Self>,
        workspace_id: &str,
    ) -> Result<Arc<ActiveConnection>, WorkspaceError> {
        if let Some(existing) = self.connections.lock().get(workspace_id).cloned() {
            return Ok(existing);
        }
        let row = self
            .find(workspace_id)
            .ok_or_else(|| WorkspaceError::NotFound {
                workspace_id: workspace_id.to_string(),
            })?;
        let binding = row.binding.ok_or_else(|| WorkspaceError::Failed {
            workspace_id: workspace_id.to_string(),
            message: format!("workspace {workspace_id} has no binding after provision"),
        })?;
        let driver = self.registry.get(&row.provider)?;

        let saver_self = self.clone();
        let saver_id = workspace_id.to_string();
        let save_fn: SaveBindingFn = Arc::new(move |new_binding: Value| {
            let s = saver_self.clone();
            let id = saver_id.clone();
            Box::pin(async move { s.save_binding(&id, new_binding) })
        });

        let environment = driver.connect(workspace_id, binding, save_fn).await?;
        let now = self.now_ms();
        let conn = Arc::new(ActiveConnection {
            driver,
            environment,
            last_activity: Mutex::new(now),
            active: AtomicUsize::new(0),
        });
        self.connections
            .lock()
            .insert(workspace_id.to_string(), conn.clone());
        self.touch(workspace_id, now);
        let due = now + self.idle_threshold_ms();
        let _ = self
            .db
            .kv_set(&Self::idle_key(workspace_id), &Value::from(due));
        self.schedule_next_idle(false);
        Ok(conn)
    }

    async fn acquire<'a>(
        self: &'a Arc<Self>,
        workspace_id: &str,
    ) -> Result<ActiveGuard<'a>, WorkspaceError> {
        if !self.connections.lock().contains_key(workspace_id) {
            self.provision(workspace_id).await?;
        }
        let lock = self.lock_for(workspace_id);
        let _guard = lock.lock().await;
        let conn = self.open(workspace_id).await?;
        *conn.last_activity.lock() = self.now_ms();
        conn.active.fetch_add(1, Ordering::AcqRel);
        Ok(ActiveGuard {
            workspaces: self,
            workspace_id: workspace_id.to_string(),
            connection: conn,
        })
    }

    pub fn driver_for(self: &Arc<Self>, workspace_id: &str) -> Arc<dyn EnvironmentDriver> {
        Arc::new(WorkspaceLazyDriver {
            workspaces: self.clone(),
            workspace_id: workspace_id.to_string(),
        })
    }

    pub fn exists(&self, workspace_id: &str) -> bool {
        self.find(workspace_id).is_some()
    }

    pub fn connected(&self, workspace_id: &str) -> bool {
        self.connections.lock().contains_key(workspace_id)
    }

    pub async fn suspend_idle(self: &Arc<Self>) -> Vec<String> {
        let now = self.now_ms();
        let pending = self.list_pending_idle();
        let mut candidates: HashSet<String> = self.connections.lock().keys().cloned().collect();
        for (id, _) in pending {
            candidates.insert(id);
        }

        let mut suspended = Vec::new();
        for workspace_id in candidates {
            let lock = self.lock_for(&workspace_id);
            let _guard = lock.lock().await;
            let connection = self.connections.lock().get(&workspace_id).cloned();
            let due_at = self.read_idle_due(&workspace_id);

            if let Some(ref conn) = connection
                && conn.active.load(Ordering::Acquire) > 0
            {
                if let Some(due) = due_at
                    && now >= due
                {
                    let _ = self.db.kv_set(
                        &Self::idle_key(&workspace_id),
                        &Value::from(now + self.idle_threshold_ms()),
                    );
                }
                continue;
            }

            let last_activity = connection.as_ref().map(|c| *c.last_activity.lock());
            let suspend_at =
                due_at.or_else(|| last_activity.map(|la| la + self.idle_threshold_ms()));

            let should_suspend = suspend_at.is_some_and(|at| now >= at);
            if !should_suspend {
                if let Some(la) = last_activity
                    && now - la >= self.keep_warm_ms()
                {
                    if due_at.is_none() {
                        let _ = self.db.kv_set(
                            &Self::idle_key(&workspace_id),
                            &Value::from(la + self.idle_threshold_ms()),
                        );
                    }
                    self.connections.lock().remove(&workspace_id);
                    self.touch(&workspace_id, la);
                }
                continue;
            }

            let Some(row) = self.find(&workspace_id) else {
                self.connections.lock().remove(&workspace_id);
                let _ = self.db.kv_remove(&Self::idle_key(&workspace_id));
                continue;
            };
            let Some(binding) = row.binding.clone() else {
                self.connections.lock().remove(&workspace_id);
                let _ = self.db.kv_remove(&Self::idle_key(&workspace_id));
                continue;
            };

            let driver = if let Some(ref conn) = connection {
                conn.driver.clone()
            } else {
                match self.registry.get(&row.provider) {
                    Ok(d) => d,
                    Err(_) => {
                        let _ = self.db.kv_set(
                            &Self::idle_key(&workspace_id),
                            &Value::from(now + self.idle_threshold_ms()),
                        );
                        continue;
                    }
                }
            };

            let saver_self = self.clone();
            let saver_id = workspace_id.clone();
            let save_fn: SaveBindingFn = Arc::new(move |new_binding: Value| {
                let s = saver_self.clone();
                let id = saver_id.clone();
                Box::pin(async move { s.save_binding(&id, new_binding) })
            });

            if driver
                .suspend_for_idle(&workspace_id, binding, save_fn)
                .await
                .is_err()
            {
                let _ = self.db.kv_set(
                    &Self::idle_key(&workspace_id),
                    &Value::from(now + self.idle_threshold_ms()),
                );
                continue;
            }

            self.connections.lock().remove(&workspace_id);
            self.touch(&workspace_id, last_activity.unwrap_or(row.last_used_at));
            let _ = self.db.kv_remove(&Self::idle_key(&workspace_id));
            suspended.push(workspace_id);
        }

        self.schedule_next_idle(true);
        suspended
    }

    pub async fn destroy(&self, workspace_id: &str) -> Result<bool, WorkspaceError> {
        let attempt = self.attempts.lock().remove(workspace_id);
        if let Some(tx) = attempt {
            let _ = tx.send(Err(WorkspaceError::NotFound {
                workspace_id: workspace_id.to_string(),
            }));
        }
        let lock = self.lock_for(workspace_id);
        let _guard = lock.lock().await;
        let Some(row) = self.find(workspace_id) else {
            return Ok(false);
        };
        self.connections.lock().remove(workspace_id);
        match self.registry.get(&row.provider) {
            Ok(driver) => {
                driver.destroy(workspace_id, row.binding).await?;
            }
            Err(err) => {
                if row.binding.is_some() {
                    return Err(err);
                }
            }
        }
        let _ = self.db.kv_remove(&Self::ws_key(workspace_id));
        let _ = self.db.kv_remove(&Self::idle_key(workspace_id));
        self.schedule_next_idle(false);
        Ok(true)
    }
}

#[async_trait]
impl WorkspaceConnector for Workspaces {
    async fn connect(&self, workspace_id: &str) -> Arc<dyn EnvironmentDriver> {
        Arc::new(WorkspaceLazyDriver {
            workspaces: Arc::new_cyclic(|_| unreachable!()),
            workspace_id: workspace_id.to_string(),
        })
    }
}

/// Newtype wrapper around `Arc<Workspaces>` so `WorkspaceConnector` acquires cleanly.
pub struct WorkspacesConnector(pub Arc<Workspaces>);

#[async_trait]
impl WorkspaceConnector for WorkspacesConnector {
    async fn connect(&self, workspace_id: &str) -> Arc<dyn EnvironmentDriver> {
        self.0.driver_for(workspace_id)
    }
}

struct WorkspaceLazyDriver {
    workspaces: Arc<Workspaces>,
    workspace_id: String,
}

impl WorkspaceLazyDriver {
    async fn acquire_file(&self, path: &str) -> Result<ActiveGuard<'_>, EnvironmentError> {
        self.workspaces
            .acquire(&self.workspace_id)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })
    }
}

#[async_trait]
impl EnvironmentDriver for WorkspaceLazyDriver {
    fn options(&self) -> DriverOptions {
        DriverOptions::default()
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        let guard = self
            .workspaces
            .acquire(&self.workspace_id)
            .await
            .map_err(|e| EnvironmentError::SpawnFailed {
                message: e.to_string(),
            })?;
        let env = guard.connection.environment.clone();
        let res = env.spawn(spec).await;
        guard.release().await;
        res
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.read(path, range).await;
        guard.release().await;
        res
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.write(path, bytes).await;
        guard.release().await;
        res
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.append(path, bytes).await;
        guard.release().await;
        res
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.stat(path).await;
        guard.release().await;
        res
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.list(path).await;
        guard.release().await;
        res
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.remove(path).await;
        guard.release().await;
        res
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        let guard = self.acquire_file(from).await?;
        let env = guard.connection.environment.clone();
        let res = env.move_file(from, to).await;
        guard.release().await;
        res
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        let guard = self.acquire_file(path).await?;
        let env = guard.connection.environment.clone();
        let res = env.mkdir(path).await;
        guard.release().await;
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::FileType;
    use std::sync::atomic::AtomicI64;

    struct DummyEnv;

    #[async_trait]
    impl EnvironmentDriver for DummyEnv {
        async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
            Ok(SpawnOutput {
                code: Some(0),
                signal: None,
                stdout: spec.argv.join(" ").into_bytes(),
                stderr: vec![],
            })
        }
        async fn read(
            &self,
            _: &str,
            _: Option<ReadRange>,
        ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
            Ok((
                FileInfo {
                    kind: FileType::File,
                    size: 2,
                    mtime_ms: 0.0,
                },
                b"ok".to_vec(),
            ))
        }
        async fn write(&self, _: &str, _: &[u8]) -> Result<(), EnvironmentError> {
            Ok(())
        }
        async fn append(&self, _: &str, _: &[u8]) -> Result<(), EnvironmentError> {
            Ok(())
        }
        async fn stat(&self, _: &str) -> Result<FileInfo, EnvironmentError> {
            Ok(FileInfo {
                kind: FileType::File,
                size: 2,
                mtime_ms: 0.0,
            })
        }
        async fn list(&self, _: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
            Ok(vec![])
        }
        async fn remove(&self, _: &str) -> Result<(), EnvironmentError> {
            Ok(())
        }
        async fn move_file(&self, _: &str, _: &str) -> Result<(), EnvironmentError> {
            Ok(())
        }
        async fn mkdir(&self, _: &str) -> Result<(), EnvironmentError> {
            Ok(())
        }
    }

    struct MockWorkspaceDriver {
        creates: AtomicUsize,
        connects: AtomicUsize,
        suspends: AtomicUsize,
        destroys: AtomicUsize,
    }

    impl MockWorkspaceDriver {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                creates: AtomicUsize::new(0),
                connects: AtomicUsize::new(0),
                suspends: AtomicUsize::new(0),
                destroys: AtomicUsize::new(0),
            })
        }
    }

    #[async_trait]
    impl WorkspaceDriver for MockWorkspaceDriver {
        fn provider(&self) -> &str {
            "mock"
        }

        async fn create(&self, workspace_id: &str) -> Result<Value, WorkspaceError> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(serde_json::json!({ "box": workspace_id }))
        }

        async fn connect(
            &self,
            _workspace_id: &str,
            _binding: Value,
            save_binding: SaveBindingFn,
        ) -> Result<Arc<dyn EnvironmentDriver>, WorkspaceError> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            save_binding(serde_json::json!({ "connected": true })).await?;
            Ok(Arc::new(DummyEnv))
        }

        async fn suspend_for_idle(
            &self,
            _workspace_id: &str,
            _binding: Value,
            save_binding: SaveBindingFn,
        ) -> Result<(), WorkspaceError> {
            self.suspends.fetch_add(1, Ordering::SeqCst);
            save_binding(serde_json::json!({ "suspended": true })).await?;
            Ok(())
        }

        async fn destroy(
            &self,
            _workspace_id: &str,
            _binding: Option<Value>,
        ) -> Result<(), WorkspaceError> {
            self.destroys.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn workspace_coalesces_provision_connects_lazy_and_suspends_on_idle() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let reg = WorkspaceDriverRegistry::new();
        let drv = MockWorkspaceDriver::new();
        reg.register(drv.clone());

        let clock = Arc::new(AtomicI64::new(1_000));
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let clock_clone = clock.clone();
        let scheduled_clone = scheduled.clone();

        let workspaces = Workspaces::new(
            db,
            reg,
            WorkspacesConfig {
                idle_threshold: Duration::from_secs(60),
                keep_warm: Duration::from_secs(30),
                now_ms: Arc::new(move || clock_clone.load(Ordering::SeqCst)),
                on_idle_scheduled: Some(Arc::new(move |ts| {
                    scheduled_clone.lock().push(ts);
                })),
            },
        );

        let id = workspaces.create("mock", None).await.unwrap();
        assert!(is_workspace_id(&id));
        assert!(workspaces.exists(&id));
        // Conflict on different provider
        assert!(matches!(
            workspaces.create("other", Some(&id)).await,
            Err(WorkspaceError::CreateConflict { .. })
        ));

        // Coalesced concurrent provision invokes driver.create only once.
        let (a, b) = tokio::join!(workspaces.provision(&id), workspaces.provision(&id));
        assert_eq!(a.unwrap().id, id);
        assert_eq!(b.unwrap().id, id);
        assert_eq!(drv.creates.load(Ordering::SeqCst), 1);

        // Lazy connect wakes workspace and runs operation
        let connector = WorkspacesConnector(workspaces.clone());
        let env = connector.connect(&id).await;
        let out = env
            .spawn(SpawnSpec {
                argv: vec!["uname".into()],
                cwd: "/".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(out.stdout, b"uname");
        assert!(workspaces.connected(&id));
        assert!(!scheduled.lock().is_empty());

        // Advance past keep_warm (30s) -> disconnects warm handle without suspending sandbox
        clock.store(35_000, Ordering::SeqCst);
        let sus1 = workspaces.suspend_idle().await;
        assert!(sus1.is_empty());
        assert!(!workspaces.connected(&id));
        assert_eq!(drv.suspends.load(Ordering::SeqCst), 0);

        // Advance past idle_threshold (60s) -> suspends sandbox
        clock.store(65_000, Ordering::SeqCst);
        let sus2 = workspaces.suspend_idle().await;
        assert_eq!(sus2, vec![id.clone()]);
        assert_eq!(drv.suspends.load(Ordering::SeqCst), 1);

        // Destroy deletes workspace and invokes driver.destroy
        assert!(workspaces.destroy(&id).await.unwrap());
        assert!(!workspaces.exists(&id));
        assert_eq!(drv.destroys.load(Ordering::SeqCst), 1);
    }
}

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
}

mod driver;
mod idle;
mod lazy;
mod lifecycle;

pub use self::driver::{
    SaveBindingFn, SaveBindingFuture, WorkspaceDriver, WorkspaceDriverRegistry,
};
use self::idle::ActiveGuard;
use self::lazy::WorkspaceLazyDriver;
pub use self::lazy::WorkspacesConnector;

#[cfg(test)]
mod tests;

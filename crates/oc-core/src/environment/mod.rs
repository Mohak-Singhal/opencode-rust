//! Environment drivers, lazy acquisition, and workspace connector abstraction
//! (`packages/core/src/environment/driver.ts`, `files.ts`, `workspace-connector.ts`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileType {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    #[serde(rename = "type")]
    pub kind: FileType,
    pub size: u64,
    pub mtime_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: FileType,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ReadRange {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DriverOptions {
    pub path: Option<String>,
    pub shell: Option<String>,
    pub home: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpawnSpec {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: HashMap<String, String>,
    pub stdin: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SpawnOutput {
    pub code: Option<i32>,
    pub signal: Option<String>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum EnvironmentError {
    #[error("Not found: {path}")]
    NotFound { path: String },
    #[error("Wrong file kind at {path}: expected {expected}, found {actual:?}")]
    WrongKind {
        path: String,
        expected: &'static str,
        actual: FileType,
    },
    #[error("Environment operation failed for {path}: {message}")]
    Failed { path: String, message: String },
    #[error("Process spawn failed: {message}")]
    SpawnFailed { message: String },
}

#[async_trait]
pub trait EnvironmentDriver: Send + Sync {
    fn options(&self) -> DriverOptions {
        DriverOptions::default()
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError>;

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError>;

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError>;

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError>;

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError>;

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError>;

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError>;

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError>;

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError>;
}

pub type AcquireDriverFuture =
    Pin<Box<dyn Future<Output = Result<Arc<dyn EnvironmentDriver>, String>> + Send>>;
pub type AcquireDriverFn = Arc<dyn Fn() -> AcquireDriverFuture + Send + Sync>;

/// `EnvironmentDriver.lazy`: acquires a concrete driver on each file or spawn operation,
/// mapping acquisition failures into typed `EnvironmentError` variants.
pub struct LazyEnvironmentDriver {
    acquire: AcquireDriverFn,
    options: DriverOptions,
}

impl LazyEnvironmentDriver {
    pub fn new(acquire: AcquireDriverFn, options: DriverOptions) -> Self {
        Self { acquire, options }
    }

    pub fn failing(message: impl Into<String>, options: DriverOptions) -> Self {
        let msg = message.into();
        Self::new(
            Arc::new(move || {
                let m = msg.clone();
                Box::pin(async move { Err(m) })
            }),
            options,
        )
    }

    async fn acquire_for_file(
        &self,
        path: &str,
    ) -> Result<Arc<dyn EnvironmentDriver>, EnvironmentError> {
        (self.acquire)()
            .await
            .map_err(|message| EnvironmentError::Failed {
                path: path.to_string(),
                message,
            })
    }
}

#[async_trait]
impl EnvironmentDriver for LazyEnvironmentDriver {
    fn options(&self) -> DriverOptions {
        self.options.clone()
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        let driver = (self.acquire)()
            .await
            .map_err(|message| EnvironmentError::SpawnFailed { message })?;
        driver.spawn(spec).await
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        self.acquire_for_file(path).await?.read(path, range).await
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        self.acquire_for_file(path).await?.write(path, bytes).await
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        self.acquire_for_file(path).await?.append(path, bytes).await
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        self.acquire_for_file(path).await?.stat(path).await
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        self.acquire_for_file(path).await?.list(path).await
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        self.acquire_for_file(path).await?.remove(path).await
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        self.acquire_for_file(from).await?.move_file(from, to).await
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        self.acquire_for_file(path).await?.mkdir(path).await
    }
}

/// `WorkspaceConnector`: obtains a lazy `EnvironmentDriver` for a `wrk_...` workspace.
#[async_trait]
pub trait WorkspaceConnector: Send + Sync {
    async fn connect(&self, workspace_id: &str) -> Arc<dyn EnvironmentDriver>;
}

/// Fail-closed connector for hosts/environments without configured workspaces.
pub struct DisabledWorkspaceConnector;

#[async_trait]
impl WorkspaceConnector for DisabledWorkspaceConnector {
    async fn connect(&self, workspace_id: &str) -> Arc<dyn EnvironmentDriver> {
        let message = format!("This host has no workspaces to connect {workspace_id}");
        Arc::new(LazyEnvironmentDriver::failing(
            message,
            DriverOptions::default(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_workspace_connector_fails_closed_on_every_op() {
        let connector = DisabledWorkspaceConnector;
        let driver = connector.connect("wrk_123").await;
        let err = driver.stat("/workspace").await.unwrap_err();
        assert_eq!(
            err,
            EnvironmentError::Failed {
                path: "/workspace".into(),
                message: "This host has no workspaces to connect wrk_123".into()
            }
        );
        let spawn_err = driver
            .spawn(SpawnSpec {
                argv: vec!["echo".into()],
                cwd: "/workspace".into(),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(
            spawn_err,
            EnvironmentError::SpawnFailed {
                message: "This host has no workspaces to connect wrk_123".into()
            }
        );
    }
}

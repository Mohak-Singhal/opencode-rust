//! Connector adapters and the lazily connecting environment driver.

use super::*;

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

pub(super) struct WorkspaceLazyDriver {
    pub(super) workspaces: Arc<Workspaces>,
    pub(super) workspace_id: String,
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

//! Workspace driver trait, binding callbacks and the provider registry.

use super::*;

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

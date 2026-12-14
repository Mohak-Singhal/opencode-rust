//! Unit tests for `workspace`.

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

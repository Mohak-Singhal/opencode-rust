//! Workspace lifecycle: create, attach, provision, connect and destroy.

use super::*;

impl Workspaces {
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

    pub(super) async fn open(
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

    pub(super) async fn acquire<'a>(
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

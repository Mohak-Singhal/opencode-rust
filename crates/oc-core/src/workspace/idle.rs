//! Idle tracking: the active-connection guard, idle scheduling and suspension.

use super::*;

pub(super) struct ActiveGuard<'a> {
    pub(super) workspaces: &'a Workspaces,
    pub(super) workspace_id: String,
    pub(super) connection: Arc<ActiveConnection>,
}

impl<'a> ActiveGuard<'a> {
    pub(super) async fn release(self) {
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

impl Workspaces {
    pub(super) fn read_idle_due(&self, workspace_id: &str) -> Option<i64> {
        self.db
            .kv_get(&Self::idle_key(workspace_id))
            .ok()
            .flatten()
            .and_then(|v| v.as_i64())
    }

    pub(super) fn list_pending_idle(&self) -> Vec<(String, i64)> {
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

    pub(super) fn schedule_next_idle(&self, force: bool) {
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
}

//! `Automations` engine implementation: row loading, due evaluation and
//! dispatch (extracted from `automation/mod.rs`; behavior-neutral relocation).

use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use rusqlite::types::Value as Sql;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};

use super::{
    AutomationError, Automations, COLUMNS, Clock, Doorbell, Lease, Prompter, Row, Settings,
    is_absolute, settings_of, text,
};
use oc_schema::types::SessionInfo;

impl Automations {
    pub fn new(app: &Arc<crate::app::App>) -> Arc<Automations> {
        Self::with_clock(app, Clock::System)
    }

    pub fn with_clock(app: &Arc<crate::app::App>, clock: Clock) -> Arc<Automations> {
        Arc::new_cyclic(|this| Automations {
            db: app.db.clone(),
            app: Arc::downgrade(app),
            engine: OnceLock::new(),
            prompter: OnceLock::new(),
            doorbell: Doorbell::default(),
            owner: uuid::Uuid::new_v4().to_string(),
            lease: Mutex::new(Lease::default()),
            clock,
            watches: Mutex::new(HashMap::new()),
            this: this.clone(),
            inflight: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub fn set_engine(&self, engine: Weak<crate::runner::Engine>) {
        let _ = self.engine.set(engine);
    }

    pub fn set_prompter(&self, prompter: Arc<dyn Prompter>) {
        let _ = self.prompter.set(prompter);
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    /// `info(row)` with this process's in-flight runs (`toInfo(row, inflight.has(id))` upstream).
    pub(super) fn info(&self, row: &Row) -> Value {
        row.info(self.inflight.lock().contains_key(&row.id))
    }

    pub(super) fn inflight_enter(&self, id: &str) {
        *self.inflight.lock().entry(id.to_string()).or_default() += 1;
    }

    pub(super) fn inflight_leave(map: &Arc<Mutex<HashMap<String, usize>>>, id: &str) {
        let mut guard = map.lock();
        match guard.get_mut(id) {
            Some(count) if *count > 1 => *count -= 1,
            Some(_) => {
                guard.remove(id);
            }
            None => {}
        }
    }

    /// This process's lease owner id.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn engine(&self) -> Option<Arc<crate::runner::Engine>> {
        self.engine.get().and_then(Weak::upgrade)
    }

    pub(crate) fn app(&self) -> Option<Arc<crate::app::App>> {
        self.app.upgrade()
    }

    pub(super) fn runner(&self) -> Result<Arc<crate::runner::Engine>, AutomationError> {
        self.engine()
            .ok_or_else(|| AutomationError::Other("Session runner is not available".into()))
    }

    /// The location services a session's work runs with in `directory` (`instances.provide` / `inDirectory`):
    /// plugins activated, the session's agent and the registered tools.
    pub(crate) async fn env(
        &self,
        session: &SessionInfo,
        directory: &str,
    ) -> Result<crate::runner::CheckEnv, AutomationError> {
        if !std::path::Path::new(directory).is_dir() {
            return Err(AutomationError::DirectoryNotFound(directory.to_string()));
        }
        let engine = self.runner()?;
        engine.check_env(session, directory).await.map_err(|e| {
            if std::path::Path::new(directory).is_dir() {
                AutomationError::Other(e.to_string())
            } else {
                AutomationError::DirectoryNotFound(directory.to_string())
            }
        })
    }

    pub(crate) fn session(&self, id: &str) -> Result<SessionInfo, AutomationError> {
        match self.db.session_get(id) {
            Ok(Some(s)) => Ok(s),
            _ => Err(AutomationError::SessionNotFound(id.to_string())),
        }
    }

    /// `existing(sessionID)`: the session, or `None` once it is deleted.
    pub(super) fn existing(&self, id: &str) -> Option<SessionInfo> {
        self.db.session_get(id).ok().flatten()
    }

    /// `settings(directory)`: fails with `DirectoryNotFound` when the folder is gone.
    pub async fn settings(&self, directory: &str) -> Result<Settings, AutomationError> {
        if !std::path::Path::new(directory).is_dir() {
            return Err(AutomationError::DirectoryNotFound(directory.to_string()));
        }
        if is_absolute(directory)
            && let Some(prompter) = self.prompter.get()
        {
            prompter.boot(directory).await;
        }
        let Some(engine) = self.engine() else {
            return Ok(Settings::default());
        };
        let location = engine
            .location(directory)
            .await
            .map_err(|_| AutomationError::DirectoryNotFound(directory.to_string()))?;
        Ok(settings_of(&location.entries))
    }

    /// `enabled(directory)`: whether automations are enabled in the config of `directory`; `Err` when the
    /// folder is gone.
    pub async fn enabled(&self, directory: &str) -> Result<bool, AutomationError> {
        self.settings(directory).await.map(|s| s.enabled)
    }

    /// `visible(directory)`: whether automations in `directory` may be managed. An automation whose folder is gone
    /// stays manageable, so it can be inspected and deleted.
    pub async fn visible(&self, directory: &str) -> bool {
        match self.settings(directory).await {
            Ok(settings) => settings.enabled,
            Err(_) => true,
        }
    }

    /// `findVisible(id)`: the row of an automation callers may manage: it exists and its directory has automations on.
    pub(super) async fn find_visible(&self, id: &str) -> Result<Row, AutomationError> {
        let row = self.find(id)?;
        if !self.visible(&row.directory).await {
            return Err(AutomationError::Disabled);
        }
        Ok(row)
    }

    pub(super) fn find(&self, id: &str) -> Result<Row, AutomationError> {
        let row = self
            .db
            .with(|c| {
                c.query_row(
                    &format!("SELECT {COLUMNS} FROM automation WHERE id = ?"),
                    [id],
                    Row::read,
                )
                .optional()
            })
            .map_err(|e| AutomationError::Other(e.to_string()))?;
        row.ok_or_else(|| AutomationError::NotFound(id.to_string()))
    }

    /// The row, if any (tests and the HTTP layer).
    pub fn row(&self, id: &str) -> Option<Row> {
        self.find(id).ok()
    }

    /// `settle(row, values, {evenIfPaused})`: writes what came of running `row`, but only while its run_count is the
    /// one that was read: if another process recorded a run since, as after a leader handoff mid-run, this write
    /// would clobber its state or count the run twice. A pause that landed meanwhile wins too, except with
    /// `even_if_paused`, for a run that already happened.
    pub(super) fn settle(&self, row: &Row, values: &[(&str, Sql)], even_if_paused: bool) {
        let assignments: Vec<String> = values.iter().map(|(k, _)| format!("\"{k}\" = ?")).collect();
        let status = if even_if_paused {
            "status != 'done'"
        } else {
            "status = 'active'"
        };
        let sql = format!(
            "UPDATE automation SET {} WHERE id = ? AND run_count = ? AND {status}",
            assignments.join(", ")
        );
        let mut params: Vec<Sql> = values.iter().map(|(_, v)| v.clone()).collect();
        params.push(Sql::Text(row.id.clone()));
        params.push(Sql::Integer(row.run_count));
        if let Err(e) = self
            .db
            .with(|c| c.execute(&sql, rusqlite::params_from_iter(params)))
        {
            tracing::error!(automation = %row.id, error = %e, "automation update failed");
        }
    }

    /// `pauseWith(row, now, reason)`
    pub(super) fn pause_with(&self, row: &Row, now: i64, reason: &str) {
        self.settle(
            row,
            &[
                ("status", text("paused")),
                ("last_outcome", text("failed")),
                ("last_output", text(reason)),
                ("retry_at", Sql::Null),
                ("time_updated", Sql::Integer(now)),
            ],
            true,
        );
    }

    pub(super) fn pending(&self, message_id: &str) -> bool {
        self.db
            .with(|c| {
                c.query_row(
                    "SELECT id FROM session_inbox WHERE id = ?",
                    [message_id],
                    |_| Ok(()),
                )
                .optional()
            })
            .ok()
            .flatten()
            .is_some()
    }

    pub(super) fn wake(&self, session_id: &str) {
        if let Some(prompter) = self.prompter.get() {
            prompter.wake(session_id);
        }
    }
}

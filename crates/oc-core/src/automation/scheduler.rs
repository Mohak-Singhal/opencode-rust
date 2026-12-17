//! The scheduler loop: due rows, ticks, wakeups, leader election, and first-due computation.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::OptionalExtension;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

use super::{
    AutomationError, Automations, FAILED_RETRY, LEADER_KEY, LEADER_TTL, MAX_SLEEP,
    MIN_CODE_INTERVAL, MIN_PROMPT_INTERVAL, TICK_CONCURRENCY, text, time,
};
use crate::automation::record::{COLUMNS, Row, encode_trigger, kind};
use crate::automation::time::Zone;
use crate::automation::timing::{duration, js_trim, next_cron, parse_time, relative};

impl Automations {
    pub(super) const ELIGIBLE: &'static str =
        "status = 'active' AND next_due_at <= ?1 AND (retry_at IS NULL OR retry_at <= ?1)";

    pub(super) fn due_ids(&self, from: i64) -> Vec<String> {
        self.db
            .with(|c| {
                let mut stmt = c.prepare(&format!(
                    "SELECT id FROM automation WHERE {} ORDER BY next_due_at ASC",
                    Self::ELIGIBLE
                ))?;
                stmt.query_map([from], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "automation tick failed");
                Vec::new()
            })
    }

    /// `tickAt(from)`: runs every automation due at `from`, at most once each.
    pub async fn tick_at(&self, from: i64) {
        use futures::StreamExt;
        let due = self.due_ids(from);
        let concurrency = if due.len() > 1 { TICK_CONCURRENCY } else { 1 };
        futures::stream::iter(due)
            .for_each_concurrent(concurrency, |id| async move {
                // Selection isn't admission: a timer queued behind slow actions can be paused, removed or rescheduled.
                let row = self
                    .db
                    .with(|c| {
                        c.query_row(&format!("SELECT {COLUMNS} FROM automation WHERE id = ?2 AND {}", Self::ELIGIBLE), rusqlite::params![from, id], Row::read)
                            .optional()
                    })
                    .ok()
                    .flatten();
                let Some(row) = row else { return };
                let now = self.clock.now();
                match self.run_due(&row, now).await {
                    Ok(()) => {}
                    // The folder (e.g. a removed worktree) is gone; pause rather than retrying every 5 minutes.
                    Err(AutomationError::DirectoryNotFound(directory)) => {
                        self.pause_with(&row, now, &format!("Directory no longer exists: {directory}"));
                    }
                    Err(error) => {
                        // Back off rather than retrying a failing run on every tick.
                        tracing::warn!(automation = %row.id, cause = %error, "automation failed to run");
                        self.settle(
                            &row,
                            &[
                                ("last_outcome", text("failed")),
                                ("last_output", Sql::Text(error.message())),
                                ("retry_at", Sql::Integer(now + FAILED_RETRY)),
                                ("time_updated", Sql::Integer(now)),
                            ],
                            false,
                        );
                    }
                }
            })
            .await;
    }

    /// `tick`: runs every automation that is due now.
    pub async fn tick(&self) {
        self.tick_at(self.clock.now()).await
    }

    /// `nextWake(from)`: rows due by `from` that could not run are rechecked after at most MAX_SLEEP.
    pub(super) fn next_wake(&self, from: i64) -> i64 {
        let at: Option<i64> = self
            .db
            .with(|c| c.query_row("SELECT min(next_due_at) FROM automation WHERE status = 'active' AND next_due_at > ?", [from], |r| r.get(0)))
            .ok()
            .flatten();
        match at {
            None => MAX_SLEEP,
            Some(at) => (at - self.clock.now()).clamp(0, MAX_SLEEP),
        }
    }

    /// `rewake`: a crash between admission and a session claiming the work can lose the wake. Each automation
    /// records only its last admission, not earlier pending children.
    pub(super) fn rewake(&self) {
        let sessions: Vec<String> = self
            .db
            .with(|c| {
                let mut stmt = c.prepare(
                    "SELECT DISTINCT session_inbox.session_id FROM automation INNER JOIN session_inbox ON session_inbox.id = automation.last_message_id",
                )?;
                stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "automation rewake failed");
                Vec::new()
            });
        for session in sessions {
            self.wake(&session);
        }
    }

    /// `hasActiveRows(timersOnly)`: whether any automation is active (only timers with `timers_only`).
    pub(super) fn has_active_rows(&self, timers_only: bool) -> bool {
        let sql = if timers_only {
            "SELECT id FROM automation WHERE status = 'active' AND next_due_at IS NOT NULL LIMIT 1"
        } else {
            "SELECT id FROM automation WHERE status = 'active' LIMIT 1"
        };
        self.db
            .with(|c| c.query_row(sql, [], |_| Ok(())).optional())
            .ok()
            .flatten()
            .is_some()
    }

    /// Stops every running event watch (`FiberMap.clear(watches)`).
    pub(super) fn clear_watches(&self) {
        for (_, watch) in self.watches.lock().drain() {
            watch.abort();
        }
    }

    /// Stops one event watch (`FiberMap.remove(watches, id)`).
    pub(super) fn remove_watch(&self, id: &str) {
        if let Some(watch) = self.watches.lock().remove(id) {
            watch.abort();
        }
    }

    /// `claimLeader(now)`: takes or renews the lease on KV `automation:leader` when it is ours or has expired.
    pub fn claim_leader(&self, now: i64) -> bool {
        let value = json!({ "owner": self.owner, "until": now + LEADER_TTL }).to_string();
        self.db
            .with(|c| {
                c.query_row(
                    "INSERT INTO kv (key, value, time_created, time_updated) VALUES (?1, ?2, ?3, ?3) \
                     ON CONFLICT (key) DO UPDATE SET value = ?2, time_updated = ?3 \
                     WHERE json_extract(kv.value, '$.owner') = ?4 OR json_extract(kv.value, '$.until') <= ?3 \
                     RETURNING key",
                    rusqlite::params![LEADER_KEY, value, now, self.owner],
                    |_| Ok(()),
                )
                .optional()
            })
            .ok()
            .flatten()
            .is_some()
    }

    /// `releaseLeader`
    pub fn release_leader(&self) {
        self.clear_watches();
        {
            let mut lease = self.lease.lock();
            lease.leading = false;
            lease.checked = true;
        }
        let _ = self.db.with(|c| {
            c.execute(
                "DELETE FROM kv WHERE key = ? AND json_extract(value, '$.owner') = ?",
                rusqlite::params![LEADER_KEY, self.owner],
            )
        });
    }

    pub(super) async fn has_enabled_active_rows(&self) -> bool {
        let dirs: Vec<String> = self
            .db
            .with(|c| {
                let mut stmt =
                    c.prepare("SELECT DISTINCT directory FROM automation WHERE status = 'active'")?;
                stmt.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .unwrap_or_default();
        for dir in dirs {
            if self.enabled(&dir).await.unwrap_or(true) {
                return true;
            }
        }
        false
    }

    pub(super) async fn iteration(self: &Arc<Self>) {
        self.doorbell.close();
        let active = self.has_enabled_active_rows().await;
        let (leading, checked) = {
            let lease = self.lease.lock();
            (lease.leading, lease.checked)
        };
        if !active && checked {
            if leading {
                self.release_leader();
            }
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        if !active && self.has_active_rows(false) {
            if leading {
                self.release_leader();
            } else {
                self.lease.lock().checked = true;
            }
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        let now = self.clock.now();
        if !self.claim_leader(now) {
            self.clear_watches();
            {
                let mut lease = self.lease.lock();
                lease.leading = false;
                lease.checked = true;
            }
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        if !leading {
            {
                let mut lease = self.lease.lock();
                lease.leading = true;
                lease.checked = true;
            }
            self.rewake();
        }
        if !active {
            self.release_leader();
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        // No timer tick or next-slot query for event-only databases; timer-only databases need no extra probe.
        if self.reconcile_watches() > 0 && !self.has_active_rows(true) {
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        let me = self.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis((LEADER_TTL / 3) as u64)).await;
                me.claim_leader(me.clock.now());
            }
        });
        self.tick_at(now).await;
        heartbeat.abort();
        if !self.has_active_rows(false) {
            self.release_leader();
            self.doorbell.wait(MAX_SLEEP).await;
            return;
        }
        let wait = self.next_wake(now);
        if wait > 0 {
            self.doorbell.wait(wait).await;
        }
    }

    /// `run`: runs automations whenever one falls due, until the task is dropped; the lease is released on the way
    /// out.
    pub async fn run(self: Arc<Self>) {
        struct Release(Arc<Automations>);
        impl Drop for Release {
            fn drop(&mut self) {
                self.0.release_leader();
            }
        }
        let _release = Release(self.clone());
        loop {
            self.iteration().await;
        }
    }

    pub(super) fn resolve_zone(tz: Option<&str>) -> Result<Zone, AutomationError> {
        match tz {
            None => Ok(time::zone_make_local()),
            Some(tz) => time::zone_make_named(tz)
                .ok_or_else(|| AutomationError::Invalid(format!("Unknown time zone: {tz}"))),
        }
    }

    /// `firstDue(trigger, action, zone, now)`: the trigger as stored, with a relative `at` fixed to an instant, and
    /// its first due time.
    pub(super) fn first_due(
        trigger: &Value,
        action: &Value,
        zone: &Zone,
        now: i64,
    ) -> Result<(Value, Option<i64>), AutomationError> {
        let s = |k: &str| {
            trigger
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let trigger = encode_trigger(trigger);
        match kind(&trigger) {
            "event" => Ok((trigger, None)),
            "at" => {
                let input = s("at");
                let Some(at) = parse_time(&input, zone, now) else {
                    return Err(AutomationError::Invalid(format!("Invalid time: {input}")));
                };
                if at <= now {
                    return Err(AutomationError::Invalid(format!(
                        "Time is in the past: {input}"
                    )));
                }
                let stored = if relative(js_trim(&input)).is_some() {
                    let mut stored = json!({ "type": "at", "at": time::format_iso(at) });
                    if let Some(tz) = trigger.get("tz") {
                        stored["tz"] = tz.clone();
                    }
                    stored
                } else {
                    trigger
                };
                Ok((stored, Some(at)))
            }
            "every" => {
                let every = duration(&s("every"))?;
                let code = kind(action) == "code";
                if every
                    < if code {
                        MIN_CODE_INTERVAL
                    } else {
                        MIN_PROMPT_INTERVAL
                    }
                {
                    return Err(AutomationError::Invalid(
                        if code {
                            "every must be at least 15 seconds"
                        } else {
                            "every must be at least 1 minute"
                        }
                        .into(),
                    ));
                }
                Ok((trigger, Some(now + every as i64)))
            }
            _ => {
                let expr = s("cron");
                let cron = time::cron_parse(&expr, Some(zone)).map_err(AutomationError::Invalid)?;
                if cron.seconds_len() != 1 {
                    return Err(AutomationError::Invalid(
                        "cron must run at most once a minute".into(),
                    ));
                }
                let next = next_cron(&cron, now)
                    .ok_or_else(|| AutomationError::Invalid(format!("cron never runs: {expr}")))?;
                Ok((trigger, Some(next)))
            }
        }
    }
}

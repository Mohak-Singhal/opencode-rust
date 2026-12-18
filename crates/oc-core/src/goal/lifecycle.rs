//! The `/goal` command, the idle hook, and the event watcher that keeps goals in sync with their sessions.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oc_schema::event::Delivery;
use oc_schema::types::{Metadata, SessionInfo};
use serde_json::{Value, json};

use super::{
    Admit, Background, Goal, KICKOFF, MAX_OBJECTIVE, MAX_ROUNDS, PLUGIN_ID, USAGE, WAIT_LIMIT,
    WATCHED, goal_metadata, key, next_updated_at, now, number, pause_active, pending, read,
    replace, settle, write,
};
use crate::goal::text::{
    continuation, describe, escape, js_trim, render, truncate, unquote, utf16_len,
};
use crate::runner::Engine;

impl Engine {
    /// Whether the built-in goal plugin runs at the session's location (`-opencode.goal` removes it).
    pub fn goal_enabled(&self, session: &SessionInfo) -> bool {
        self.app.plugins.builtin_enabled(
            &crate::location::canonical_directory(&session.location.directory),
            PLUGIN_ID,
        )
    }

    /// `ctx.session.synthetic(...)`: admit and wake the session unless it is reverted.
    pub async fn goal_synthetic(
        &self,
        session_id: &str,
        text: String,
        description: Option<String>,
        metadata: Metadata,
        delivery: Option<Delivery>,
    ) -> anyhow::Result<()> {
        self.app
            .sessions
            .synthetic(
                session_id,
                None,
                text,
                description,
                Some(metadata),
                delivery,
            )
            .await?;
        if self.app.sessions.get(session_id)?.revert.is_none()
            && let Some(c) = self.app.coordinator.get()
        {
            c.wake(session_id, crate::inbox::Scope::Input);
        }
        Ok(())
    }

    /// The `goal` command's `execute`. `text` is the prompt text, `attached` whether the prompt carries files,
    /// agents or skills. Errors are the command's failure message.
    pub async fn goal_command(
        &self,
        session_id: &str,
        text: &str,
        attached: bool,
    ) -> Result<Admit, String> {
        let (db, bus) = (&self.app.db, &self.app.bus);
        let fail = |e: anyhow::Error| e.to_string();
        let text = unquote(js_trim(text));
        let control = text.to_lowercase();
        let goal = read(db, session_id).map_err(fail)?;
        if text.is_empty() {
            return Err(match goal {
                Some(goal) => format!("{}\n{USAGE}", describe(&goal)),
                None => USAGE.to_string(),
            });
        }
        let boot = self.goals.boot.clone();
        match control.as_str() {
            "pause" => {
                let Some(goal) = goal.filter(|g| g.status() == "active") else {
                    return Err("No active goal to pause.".into());
                };
                // The user's command wins over the loop, so it writes without the loop's guard.
                let next = goal.with(vec![
                    ("status", json!("paused")),
                    ("reason", json!("Paused by the user")),
                    ("updatedAt", number(next_updated_at(&goal))),
                ]);
                write(db, bus, session_id, Some(&next)).map_err(fail)?;
                return Ok(Admit::None);
            }
            "resume" => {
                let Some(goal) = goal.filter(|g| g.status() == "paused") else {
                    return Err("No paused goal to resume.".into());
                };
                let resumed = Goal::new(vec![
                    ("id", json!(goal.id())),
                    ("objective", json!(goal.objective())),
                    ("status", json!("active")),
                    // The resume continuation is the first round of the new budget.
                    ("rounds", json!(1)),
                    ("maxRounds", number(goal.max_rounds())),
                    ("boot", json!(boot)),
                    ("updatedAt", number(next_updated_at(&goal))),
                ]);
                write(db, bus, session_id, Some(&resumed)).map_err(fail)?;
                return Ok(Admit::Synthetic {
                    text: continuation(&resumed, &[Some("The user resumed the goal.")]),
                    description: None,
                    metadata: goal_metadata(resumed.id()),
                    delivery: false,
                });
            }
            "clear" => {
                if goal.is_none() {
                    return Err("No goal is set.".into());
                }
                write(db, bus, session_id, None).map_err(fail)?;
                return Ok(Admit::None);
            }
            _ => {}
        }
        let length = utf16_len(&text);
        if length > MAX_OBJECTIVE {
            return Err(format!(
                "A goal objective is limited to {MAX_OBJECTIVE} characters (got {length})."
            ));
        }
        let created = Goal::new(vec![
            ("id", json!(uuid::Uuid::new_v4().to_string())),
            ("objective", json!(text)),
            ("status", json!("active")),
            ("rounds", json!(0)),
            ("maxRounds", json!(MAX_ROUNDS)),
            ("boot", json!(boot)),
            ("updatedAt", number(now())),
        ]);
        write(db, bus, session_id, Some(&created)).map_err(fail)?;
        let session = self
            .app
            .sessions
            .get(session_id)
            .map_err(|e| e.to_string())?;
        // Titles come from the first user message, and a notice kickoff is not one, so name the session here.
        if crate::session::title::is_untitled(&session) {
            self.app
                .sessions
                .rename(session_id, &truncate(&text, 60))
                .map_err(|e| e.to_string())?;
        }
        let kickoff = render(KICKOFF, &[("objective", &escape(&text))]);
        let metadata = goal_metadata(created.id());
        // Timelines show a described synthetic message as one notice row instead of the whole kickoff. Only a
        // prompt can carry attachments, so those still go through as the user's message.
        if attached {
            return Ok(Admit::Prompt {
                text: kickoff,
                metadata,
            });
        }
        Ok(Admit::Synthetic {
            text: kickoff,
            description: Some(format!("Goal: {}", truncate(&text, 120))),
            metadata,
            delivery: true,
        })
    }

    /// `SessionBackground.outstanding`: background jobs still running for the session or any descendant.
    pub fn outstanding(&self, session_id: &str) -> Background {
        crate::job::outstanding(&self.app, session_id, &[])
    }

    /// The goal plugin's `experimental.idle` hook. Failures pause the goal instead of failing the execution.
    pub async fn goal_idle(self: &Arc<Self>, session_id: &str, background: &Background) {
        if let Err(error) = self.goal_idle_inner(session_id, background).await {
            tracing::warn!(sessionID = session_id, %error, "goal continuation failed");
            let _ = pause_active(
                &self.app.db,
                &self.app.bus,
                session_id,
                "The goal stopped after an error",
            );
        }
    }

    /// Starts the goal plugin's event subscription (watchdog and lifecycle).
    pub(crate) fn goal_spawn(self: &Arc<Self>) {
        let mut rx = self.app.bus.subscribe();
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let event = match rx.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                };
                if !WATCHED.contains(&event.kind.as_str()) {
                    continue;
                }
                let Some(engine) = me.upgrade() else { return };
                let session_id = event
                    .data
                    .get("sessionID")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                engine.goal_event(&event.kind, &session_id, &event.data);
            }
        });
    }

    pub(super) fn goal_event(self: &Arc<Self>, kind: &str, session_id: &str, data: &Value) {
        let (db, bus) = (&self.app.db, &self.app.bus);
        if kind == "session.deleted" {
            self.goals.remove_timer(session_id);
            let _ = db.kv_remove(&key(session_id));
            return;
        }
        // Only sessions whose location runs the plugin.
        if let Ok(Some(session)) = db.session_get(session_id)
            && !self.goal_enabled(&session)
        {
            return;
        }
        match kind {
            "session.step.started" | "session.step.ended" => {
                if let Err(error) = self.goal_touch(session_id) {
                    tracing::warn!(sessionID = session_id, %error, "failed to note goal activity");
                }
            }
            "session.execution.started" => self.goals.remove_timer(session_id),
            "session.inbox.cancelled" | "session.revert.committed" => {
                if let Ok(Some(goal)) = read(db, session_id)
                    && !pending(bus, session_id, goal.id())
                    && !self
                        .goal_round(session_id, goal.id())
                        .map(|r| r.found)
                        .unwrap_or(true)
                    && replace(db, bus, session_id, &goal, None).unwrap_or(false)
                {
                    self.goals.remove_timer(session_id);
                }
            }
            "session.execution.succeeded" => {
                if let Err(error) = self.goal_watch(session_id) {
                    tracing::warn!(sessionID = session_id, %error, "failed to watch a waiting goal");
                }
            }
            "session.execution.interrupted" | "session.execution.failed" => {
                // Shutdown keeps the goal active; the next process sees the boot change and pauses it.
                if kind == "session.execution.interrupted"
                    && data.get("reason").and_then(Value::as_str) != Some("user")
                {
                    return;
                }
                let reason = if kind == "session.execution.failed" {
                    format!(
                        "The session failed: {}",
                        data.pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    )
                } else {
                    "Stopped by the user".to_string()
                };
                if let Err(error) = pause_active(db, bus, session_id, &reason) {
                    tracing::warn!(sessionID = session_id, %error, "failed to pause goal");
                }
            }
            _ => {}
        }
    }

    /// `watch(sessionID)`: (re)start the session's wait timer while its goal is active.
    pub(super) fn goal_watch(self: &Arc<Self>, session_id: &str) -> anyhow::Result<()> {
        let Some(goal) = read(&self.app.db, session_id)?.filter(|g| g.status() == "active") else {
            return Ok(());
        };
        let generation = self.goals.generation.fetch_add(1, Ordering::SeqCst);
        let me = Arc::downgrade(self);
        let id = session_id.to_string();
        let wait = *self.goals.wait.lock();
        let mut timers = self.goals.timers.lock();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let Some(engine) = me.upgrade() else { return };
            let reason = format!(
                "Nothing ran for {} minutes while the goal waited on background work",
                WAIT_LIMIT.as_secs() / 60
            );
            if let Err(error) = settle(
                &engine.app.db,
                &engine.app.bus,
                &id,
                &goal,
                "paused",
                &reason,
            ) {
                tracing::warn!(sessionID = %id, %error, "failed to pause a waiting goal");
            }
            let mut timers = engine.goals.timers.lock();
            if timers.get(&id).is_some_and(|(g, _)| *g == generation) {
                timers.remove(&id);
            }
        });
        if let Some((_, previous)) = timers.insert(session_id.to_string(), (generation, handle)) {
            previous.abort();
        }
        Ok(())
    }

    /// `touch(sessionID)`: a step anywhere below a waiting goal restarts its timer, so a healthy subagent working
    /// past the wait limit does not pause the goal it works for.
    pub(super) fn goal_touch(self: &Arc<Self>, session_id: &str) -> anyhow::Result<()> {
        if self.goals.timers.lock().is_empty() {
            return Ok(());
        }
        let get = |id: &str| -> anyhow::Result<SessionInfo> {
            self.app
                .db
                .session_get(id)?
                .ok_or_else(|| anyhow::anyhow!("Session not found: {id}"))
        };
        let mut current = get(session_id)?.parent_id;
        while let Some(id) = current {
            if self.goals.timers.lock().contains_key(&id) {
                return self.goal_watch(&id);
            }
            current = get(&id)?.parent_id;
        }
        Ok(())
    }

    /// Pauses goals an earlier process left active and drops goals of deleted sessions (run when a location
    /// activates the plugin). This assumes one server process per database.
    pub(crate) fn goal_scan(&self) {
        let (db, bus) = (&self.app.db, &self.app.bus);
        let prefix = key("");
        let mut after: Option<String> = None;
        loop {
            let (entries, next) = match db.kv_scan(&prefix, after.as_deref(), Some(100)) {
                Ok(page) => page,
                Err(error) => {
                    tracing::warn!(%error, "failed to pause goals left by an earlier process");
                    return;
                }
            };
            for (entry, value) in entries {
                let session_id = &entry[prefix.len()..];
                match db.session_get(session_id) {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = db.kv_remove(&entry);
                        continue;
                    }
                    Err(_) => continue,
                }
                let Some(goal) = Goal::decode(&value)
                    .filter(|g| g.status() == "active" && g.boot() != self.goals.boot)
                else {
                    continue;
                };
                if let Err(error) = settle(
                    db,
                    bus,
                    session_id,
                    &goal,
                    "paused",
                    "The server restarted while the goal was active",
                ) {
                    tracing::warn!(%error, "failed to pause goals left by an earlier process");
                }
            }
            match next {
                Some(n) => after = Some(n),
                None => return,
            }
        }
    }
}

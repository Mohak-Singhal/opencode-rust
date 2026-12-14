//! The execution driver loop: draining a session's inbox turn by turn, idle hooks, and title generation.

use std::sync::Arc;

use oc_schema::event::SessionEvent;
use oc_schema::types::SessionError;
use tokio_util::sync::CancellationToken;

use super::{Engine, settle_stale};
use crate::bus::Durable1;
use crate::coordinator::DrainError;
use crate::inbox;
use crate::inbox::Scope;

impl Engine {
    /// `drain`: `Effect.fn("SessionRunner.drain", { root: true })`, so each drain is one turn under a trace of its
    /// own, whatever woke it (`oc_util::trace::root`); the work it forks keeps that trace.
    pub async fn drain(
        self: &Arc<Self>,
        session_id: &str,
        force: bool,
        promotable: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        // Boxed: the turn's future is large and is not built on the execution task's stack.
        oc_util::trace::root(Box::pin(
            self.drain_turn(session_id, force, promotable, cancel),
        ))
        .await
    }

    pub(super) async fn drain_turn(
        self: &Arc<Self>,
        session_id: &str,
        mut force: bool,
        promotable: Scope,
        cancel: CancellationToken,
    ) -> Result<(), DrainError> {
        let bus = &self.app.bus;
        let locks = &self.app.sessions.locks;
        let mut continuing = false;
        let mut step: u32 = 1;
        let mut entering = true;
        // Whether a step ran in this drain: only drains that ran the model reach the idle hook.
        let mut stepped = false;
        if !force {
            let Some(pending) = inbox::next_promotable(bus, session_id, Scope::Input)? else {
                return Ok(());
            };
            if promotable == Scope::Steer
                && pending.delivery == oc_schema::event::Delivery::Queue
                && !pending.is_control()
            {
                return Ok(());
            }
        }
        // The execution runs inside the session's Location (`instances.provide(session)`): one whose directory is
        // gone fails before anything is delivered.
        if let Ok(session) = self.app.sessions.get(session_id) {
            self.location(&session.location.directory)
                .await
                .map_err(DrainError::Failed)?;
        }
        settle_stale(bus, session_id)?;
        loop {
            if cancel.is_cancelled() {
                return Err(DrainError::Interrupted);
            }
            // ---- advanceToStep ----
            let ready = loop {
                if let Ok(session) = self.app.sessions.get(session_id)
                    && self
                        .locations
                        .lock()
                        .get(&session.location.directory)
                        .is_some_and(|l| l.is_closed())
                {
                    self.app.model_transport.close(session_id);
                    self.locations.lock().retain(|_, l| !l.is_closed());
                    oc_util::trace::reroot();
                    continue;
                }
                let pending = {
                    let lock = locks.get(session_id);
                    let _g = lock.lock().await;
                    let next = inbox::next_promotable(
                        bus,
                        session_id,
                        if entering || !continuing {
                            Scope::Input
                        } else {
                            Scope::Steer
                        },
                    )?;
                    if let Some(n) = &next {
                        if n.kind == "compaction" {
                            bus.commit(vec![
                                Durable1::from(SessionEvent::InboxDelivered {
                                    session_id: session_id.into(),
                                    inbox_id: n.id.clone(),
                                }),
                                Durable1::from(SessionEvent::CompactionStarted {
                                    session_id: session_id.into(),
                                    reason: oc_schema::message::CompactionReason::Manual,
                                    input_id: Some(n.id.clone()),
                                }),
                            ])?;
                        } else if n.kind == "move" {
                            self.app.model_transport.close(session_id);
                            let p = &n.payload;
                            bus.commit(vec![
                                Durable1::from(SessionEvent::InboxDelivered {
                                    session_id: session_id.into(),
                                    inbox_id: n.id.clone(),
                                }),
                                Durable1::from(SessionEvent::Moved {
                                    session_id: session_id.into(),
                                    location: serde_json::from_value(p["location"].clone())?,
                                    project_id: p["projectID"].as_str().unwrap_or_default().into(),
                                    subpath: p["subpath"].as_str().map(str::to_string),
                                }),
                            ])?;
                        }
                    }
                    next
                };
                if !continuing
                    && pending.as_ref().map(|p| p.delivery)
                        != Some(oc_schema::event::Delivery::Steer)
                {
                    entering = true;
                    step = 1;
                }
                if let Some(p) = &pending {
                    if p.kind == "move" {
                        self.invalidate_locations();
                        // Upstream returns `DrainResult.Moved` and drains again: a new root span.
                        oc_util::trace::reroot();
                        force = false;
                        continue;
                    }
                    if p.kind == "compaction" {
                        let input_id = p.id.clone();
                        let fail = |error: SessionError| {
                            bus.commit_one(SessionEvent::CompactionFailed {
                                session_id: session_id.into(),
                                reason: oc_schema::message::CompactionReason::Manual,
                                error,
                                input_id: Some(input_id.clone()),
                                cost: None,
                                tokens: None,
                            })
                        };
                        let result = async {
                            let sel = self.select(session_id).await?;
                            let loaded = self
                                .load_for(sel, crate::plugin_request::Kind::Compaction)
                                .await?;
                            self.compact(
                                &loaded,
                                crate::compaction::Trigger::Manual {
                                    input_id: input_id.clone(),
                                },
                                cancel.clone(),
                            )
                            .await
                        }
                        .await;
                        match result {
                            Ok(outcome) => {
                                // v2.4.6 llm.ts:174: a completed manual compaction clears learned media caps.
                                if matches!(outcome, crate::compaction::CompactOutcome::Completed) {
                                    crate::media_limit::MEDIA_LIMITS.clear_session(session_id);
                                }
                            }
                            Err(e)
                                if e.downcast_ref::<crate::compaction::Interrupted>().is_some()
                                    || cancel.is_cancelled() =>
                            {
                                fail(SessionError::new("aborted", "Compaction cancelled"))?;
                                return Err(DrainError::Interrupted);
                            }
                            Err(e) => {
                                fail(crate::errors::unknown(&e))?;
                            }
                        }
                        force = false;
                        continue;
                    }
                }
                if !force
                    && !continuing
                    && (pending.is_none()
                        || (pending.as_ref().unwrap().delivery
                            == oc_schema::event::Delivery::Queue
                            && promotable == Scope::Steer))
                {
                    // Control-only drains such as a manual compaction never ran the model, so they skip the hook.
                    if pending.is_some() || !stepped {
                        return Ok(());
                    }
                    // The session would go idle; a plugin may admit input to keep this execution working.
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(DrainError::Interrupted),
                        result = Box::pin(self.idle_hook(session_id)) => result.map_err(DrainError::Failed)?,
                    }
                    if !inbox::has(bus, session_id, None)? {
                        return Ok(());
                    }
                    continue;
                }
                let selected = self.prepare_context(session_id).await?;
                let scope = if entering && !continuing {
                    promotable
                } else {
                    Scope::Steer
                };
                let Some(promoted) = inbox::promote(bus, locks, session_id, scope).await? else {
                    continue;
                };
                if promoted > 0
                    && selected.session.parent_id.is_none()
                    && crate::title::is_untitled(&selected.session)
                    && self.spawn_title(session_id)
                {
                    // Upstream's forked title fiber gets its turn at the step's next yield point, before the
                    // step's model context is loaded. A task spawned from a tokio worker waits in that worker's
                    // LIFO slot (not stealable) until this task yields, which can be only once the step's request
                    // is out; yield once so the title starts first.
                    tokio::task::yield_now().await;
                }
                if promoted > 0 {
                    step = 1;
                }
                let loaded = self.load(selected).await?;
                break loaded;
            };
            // Boxed: a step (its compaction, the provider stream, the tools) is the turn's largest future.
            continuing = Box::pin(self.run_step(ready, step, cancel.clone())).await?;
            stepped = true;
            step += 1;
            force = false;
            entering = false;
        }
    }

    /// `hooks.trigger("session", "experimental.idle", {sessionID, background})`: the built-in goal plugin's hook,
    /// then the plugins'. A plugin hook failure fails the execution.
    pub(super) async fn idle_hook(self: &Arc<Self>, session_id: &str) -> anyhow::Result<()> {
        let session = self.app.sessions.get(session_id)?;
        let key = crate::location::canonical_directory(&session.location.directory);
        let background = self.outstanding(session_id);
        if self.goal_enabled(&session) {
            self.goal_idle(session_id, &background).await;
        }
        if self
            .app
            .plugins
            .has_hook(&key, "session.experimental.idle", None)
        {
            let event = serde_json::json!({ "sessionID": session_id, "background": background });
            self.app
                .plugins
                .trigger(&key, "session.experimental.idle", event)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }
        Ok(())
    }

    /// `FiberMap.run(titles, sessionID, title.generate(sessionID), { onlyIfMissing: true })`; false when one
    /// already runs.
    pub(super) fn spawn_title(self: &Arc<Self>, session_id: &str) -> bool {
        if !self.titles.lock().insert(session_id.to_string()) {
            return false;
        }
        let this = self.clone();
        let id = session_id.to_string();
        // The forked fiber keeps the drain's trace.
        tokio::spawn(oc_util::trace::inherit(async move {
            if let Err(e) = this.generate_title(&id).await {
                tracing::warn!(sessionID = %id, error = %e, "title generation failed");
            }
            this.titles.lock().remove(&id);
        }));
        true
    }
}

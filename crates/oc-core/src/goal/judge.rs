//! The idle-time judge: compacting, checking tool use, and asking the model whether the goal is met.

use std::sync::Arc;

use oc_schema::Message;
use serde_json::{Value, json};

use super::{
    Background, Goal, JUDGE, Judged, MAX_STALLS, goal_metadata, js_number, next_updated_at, number,
    parse_verdict, pending, read, replace, same_revision, settle,
};
use crate::goal::text::{continuation, escape, render, same_reason};
use crate::runner::Engine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GoalRound {
    pub found: bool,
    pub progress: bool,
}

impl Engine {
    pub(super) async fn goal_idle_inner(
        self: &Arc<Self>,
        session_id: &str,
        background: &Background,
    ) -> anyhow::Result<()> {
        let (db, bus) = (&self.app.db, &self.app.bus);
        let Some(goal) = read(db, session_id)?.filter(|g| g.status() == "active") else {
            return Ok(());
        };
        if pending(bus, session_id, goal.id()) {
            return Ok(());
        }
        if !self.goal_round(session_id, goal.id())?.found {
            return Ok(());
        }
        if goal.boot() != self.goals.boot {
            return settle(
                db,
                bus,
                session_id,
                &goal,
                "paused",
                "The server restarted while the goal was active",
            );
        }
        // The session's own running subagent, image or script wakes it with its notice, and the hook runs again then.
        // A grandchild reports to its own parent, so it would never wake this session.
        let own = |work: &Value, kinds: &[&str]| {
            work.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| kinds.contains(&k))
                && work.get("sessionID").and_then(Value::as_str) == Some(session_id)
        };
        if background
            .iter()
            .any(|w| own(w, &["subagent", "image", "codemode"]))
        {
            return Ok(());
        }
        if goal.rounds() >= goal.max_rounds() {
            let reason = format!(
                "Reached the limit of {} rounds",
                js_number(goal.max_rounds())
            );
            return settle(db, bus, session_id, &goal, "paused", &reason);
        }
        // Only the session's own shells wake it when they finish.
        let shells: Vec<String> = background
            .iter()
            .filter(|w| own(w, &["shell"]))
            .filter_map(|w| w.get("command").and_then(Value::as_str).map(str::to_string))
            .collect();
        let verdict = self.goal_judge(session_id, &goal, &shells).await?;
        if verdict != Judged::Overflow {
            self.goals.compacted.lock().remove(session_id);
        }
        // A queued input or any revision change (`/goal pause`, `clear`, new goal, etc.) supersedes this verdict.
        if crate::inbox::has(bus, session_id, None).unwrap_or(false) {
            return Ok(());
        }
        let current = read(db, session_id)?;
        if !same_revision(current.as_ref(), &goal) {
            return Ok(());
        }
        let latest = goal;
        let verdict = match verdict {
            Judged::Overflow => {
                let marker = format!("{}:{}", latest.id(), js_number(latest.updated_at()));
                let repeated = self.goals.compacted.lock().get(session_id) == Some(&marker);
                if repeated {
                    self.goals.compacted.lock().remove(session_id);
                    return settle(
                        db,
                        bus,
                        session_id,
                        &latest,
                        "paused",
                        "The goal reviewer's request is too large for the model",
                    );
                }
                self.goals
                    .compacted
                    .lock()
                    .insert(session_id.to_string(), marker);
                // The runner compacts before going idle, then runs this hook again on the smaller history.
                self.goal_compact(session_id).await?;
                return Ok(());
            }
            Judged::Verdict(None) => {
                return settle(
                    db,
                    bus,
                    session_id,
                    &latest,
                    "paused",
                    "The goal reviewer gave no usable verdict",
                );
            }
            Judged::Verdict(Some(v)) => v,
        };
        match verdict.verdict.as_str() {
            "wait" => return Ok(()),
            "done" => return settle(db, bus, session_id, &latest, "complete", &verdict.reason),
            "continue" => {}
            _ => return settle(db, bus, session_id, &latest, "paused", &verdict.reason),
        }
        let round = self.goal_round(session_id, latest.id())?;
        if !round.found {
            return Ok(());
        }
        let stalled = same_reason(latest.reason(), &verdict.reason) || !round.progress;
        let stalls = if stalled {
            latest.stalls().unwrap_or(0.0) + 1.0
        } else {
            0.0
        };
        if stalls >= MAX_STALLS {
            return settle(
                db,
                bus,
                session_id,
                &latest,
                "paused",
                &format!("Not making progress: {}", verdict.reason),
            );
        }
        let next = latest.with(vec![
            ("rounds", number(latest.rounds() + 1.0)),
            ("stalls", number(stalls)),
            ("reason", json!(verdict.reason)),
            ("updatedAt", number(next_updated_at(&latest))),
        ]);
        if !replace(db, bus, session_id, &latest, Some(&next))? {
            return Ok(());
        }
        // No description: timelines hide the continuation, and the pinned goal shows that the loop is still running.
        let next_step = verdict
            .next_step
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("Next step: {s}"));
        let text = continuation(&next, &[Some(&verdict.reason), next_step.as_deref()]);
        self.goal_synthetic(session_id, text, None, goal_metadata(next.id()), None)
            .await
    }

    /// `ctx.session.compact({sessionID})`: admit a compaction and wake the session.
    pub(super) async fn goal_compact(&self, session_id: &str) -> anyhow::Result<()> {
        self.app.sessions.compact(session_id, None).await?;
        if let Some(c) = self.app.coordinator.get() {
            c.wake(session_id, crate::inbox::Scope::Input);
        }
        Ok(())
    }

    /// Inspects the goal's latest kickoff/continuation round in the active history window, ignoring durable
    /// `reminder: true` entries. Returns `{ found: false, progress: false }` when no kickoff/continuation is present.
    pub(super) fn goal_round(&self, session_id: &str, goal_id: &str) -> anyhow::Result<GoalRound> {
        let messages = crate::session::history::load(
            &self.app.db,
            session_id,
            crate::session::history::Boundary::Latest,
        )?;
        let of_goal = |m: &Message| match m {
            Message::Synthetic { metadata, .. } | Message::User { metadata, .. } => {
                let Some(meta) = metadata.as_ref() else {
                    return false;
                };
                if meta.get("reminder").and_then(Value::as_bool) == Some(true) {
                    return false;
                }
                meta.get("goalID").and_then(Value::as_str) == Some(goal_id)
            }
            _ => false,
        };
        let Some(start) = messages.iter().rposition(of_goal) else {
            return Ok(GoalRound {
                found: false,
                progress: false,
            });
        };
        let progress = messages[start + 1..].iter().any(|m| {
            matches!(m, Message::Assistant(a) if a.content.iter().any(|c| matches!(c, oc_schema::message::AssistantContent::Tool { .. })))
        });
        Ok(GoalRound {
            found: true,
            progress,
        })
    }

    /// `judge(sessionID, goal, shells)`: asks the reviewer twice at most.
    pub(super) async fn goal_judge(
        self: &Arc<Self>,
        session_id: &str,
        goal: &Goal,
        shells: &[String],
    ) -> anyhow::Result<Judged> {
        let background = if shells.is_empty() {
            "No background shells are running.".to_string()
        } else {
            let mut lines = vec!["Background shells still running:".to_string()];
            lines.extend(shells.iter().map(|c| format!("- {c}")));
            lines.push(String::new());
            lines.push("Answer \"wait\" only when the goal needs the result of one of these shells. Never wait for a long-running server such as a dev server.".to_string());
            lines.join("\n")
        };
        let wait = if shells.is_empty() {
            ""
        } else {
            "{\"verdict\":\"wait\",\"reason\":\"<the running shell whose result the goal needs>\"}\n"
        };
        let prompt = render(
            JUDGE,
            &[
                ("objective", &escape(goal.objective())),
                ("background", &background),
                ("wait", wait),
            ],
        );
        for attempt in 0..2 {
            let judged = match self.session_generate(session_id, &prompt).await {
                Ok(generated) => {
                    let verdict = parse_verdict(&generated.text);
                    // "wait" is only offered while a shell runs; without one, nothing would wake the session to judge again.
                    Judged::Verdict(verdict.filter(|v| !(v.verdict == "wait" && shells.is_empty())))
                }
                Err(e)
                    if e.downcast_ref::<oc_ai::AIError>()
                        .is_some_and(oc_ai::AIError::is_context_overflow) =>
                {
                    Judged::Overflow
                }
                Err(e) => return Err(e),
            };
            if judged != Judged::Verdict(None) || attempt == 1 {
                return Ok(judged);
            }
        }
        unreachable!()
    }
}

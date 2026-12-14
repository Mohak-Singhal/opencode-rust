//! Permissions (`core/src/permission.ts`, `core/src/permission/saved.ts`).

mod nesting;
mod types;

use crate::wildcard;
pub use oc_config::permission_policy::{Deny as PolicyDeny, Policy as PermissionPolicy};
pub use oc_config::policy::{PATH_ACTIONS, ignores_case};
use oc_schema::types::{Effect, PermissionRule, Ruleset};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::oneshot;

use self::nesting::row;
pub use self::nesting::{Nested, nested, nested_parent};
pub use self::types::{AssertInput, PermissionContext, PermissionError, Reply, Request, Source};

pub fn evaluate(action: &str, resource: &str, rules: &[PermissionRule]) -> PermissionRule {
    PermissionPolicy::from_rules(rules).evaluate(action, resource)
}

pub fn merge(sets: &[&[PermissionRule]]) -> Ruleset {
    sets.iter().flat_map(|s| s.iter().cloned()).collect()
}

tokio::task_local! {
    /// `Permission.Unattended`: rules that settle a request which would otherwise ask, for work nobody is present to
    /// answer (an automation's code). A request they do not allow is denied; configured denies still win.
    static UNATTENDED: Ruleset;
}

/// Runs `future` with the `Unattended` rules in effect (`Effect.provideService(Permission.Unattended, rules)`).
pub async fn unattended<F: std::future::Future>(rules: Ruleset, future: F) -> F::Output {
    UNATTENDED.scope(rules, future).await
}

/// The `Unattended` rules of the current task, if any.
pub fn current_unattended() -> Option<Ruleset> {
    UNATTENDED.try_with(Clone::clone).ok()
}

pub fn missing_agent_permissions() -> Ruleset {
    vec![PermissionRule {
        action: "*".into(),
        resource: "*".into(),
        effect: Effect::Deny,
    }]
}

struct Pending {
    request: Request,
    agent: Option<String>,
    tx: oneshot::Sender<Result<(), PermissionError>>,
}

pub struct Permissions {
    ctx: Arc<dyn PermissionContext>,
    pending: Mutex<indexmap::IndexMap<String, Pending>>,
    closed: Mutex<bool>,
}

pub enum Evaluated {
    Deny(Ruleset),
    Allow(Ruleset),
    Ask(Ruleset),
}

impl Permissions {
    pub fn new(ctx: Arc<dyn PermissionContext>) -> Self {
        Permissions {
            ctx,
            pending: Mutex::new(Default::default()),
            closed: Mutex::new(false),
        }
    }

    fn evaluate_input(&self, input: &AssertInput) -> Option<Evaluated> {
        let configured = self
            .ctx
            .configured_policy(&input.session_id, input.agent.as_deref())?;
        let configured_rules = configured.relevant(&input.action);
        if configured.evaluate_all(&input.action, &input.resources) == Effect::Deny {
            return Some(Evaluated::Deny(configured_rules));
        }
        let saved = self.ctx.saved(&input.session_id);
        let policy = PermissionPolicy::fallback(configured, PermissionPolicy::from_rules(&saved));
        // Preserve an ordered flat view for hook/unattended behavior. `relevant` intentionally
        // orders fallback rules for diagnostics, so it cannot serve as a lossless evaluation list.
        let rules = merge(&[&configured_rules, &saved]);
        Some(match policy.evaluate_all(&input.action, &input.resources) {
            Effect::Deny => Evaluated::Deny(policy.relevant(&input.action)),
            Effect::Ask => Evaluated::Ask(rules.clone()),
            Effect::Allow => {
                // `explicitActions` (`permission/policy.ts`): `artifact_publish` is granted only
                // by an allow that names it; a blanket allow asks instead. Denies and asks by any
                // pattern still apply above.
                if input.action == "artifact_publish"
                    && !input.resources.is_empty()
                    && !input.resources.iter().all(|resource| {
                        rules.iter().any(|rule| {
                            rule.effect == Effect::Allow
                                && rule.action == "artifact_publish"
                                && crate::wildcard::matches(resource, &rule.resource)
                        })
                    })
                {
                    Evaluated::Ask(rules)
                } else {
                    Evaluated::Allow(rules)
                }
            }
        })
    }

    /// `evaluateInput` including the `permission.evaluate` hook (not run for config denies).
    async fn evaluate_hooked(&self, input: &AssertInput) -> Option<(Evaluated, Option<String>)> {
        let evaluated = self.evaluate_input(input)?;
        let (effect, rules) = match evaluated {
            Evaluated::Deny(rules) => return Some((Evaluated::Deny(rules), None)),
            Evaluated::Allow(rules) => ("allow", rules),
            Evaluated::Ask(rules) => ("ask", rules),
        };
        let mut event = serde_json::Map::new();
        event.insert("sessionID".into(), Value::String(input.session_id.clone()));
        if let Some(agent) = &input.agent {
            event.insert("agent".into(), Value::String(agent.clone()));
        }
        event.insert("action".into(), Value::String(input.action.clone()));
        event.insert(
            "resources".into(),
            serde_json::to_value(&input.resources).unwrap_or_default(),
        );
        if let Some(metadata) = &input.metadata {
            event.insert("metadata".into(), Value::Object(metadata.clone()));
        }
        if let Some(source) = row(&input.source) {
            event.insert(
                "source".into(),
                serde_json::to_value(source).unwrap_or_default(),
            );
        }
        event.insert("effect".into(), Value::String(effect.into()));
        let out = self
            .ctx
            .evaluate_hook(&input.session_id, Value::Object(event))
            .await;
        let message = out.get("message").and_then(Value::as_str).map(String::from);
        let evaluated = match out.get("effect").and_then(Value::as_str).unwrap_or(effect) {
            "deny" => Evaluated::Deny(rules),
            "allow" => Evaluated::Allow(rules),
            _ => Evaluated::Ask(rules),
        };
        // Nobody is present to answer: the unattended rules settle the ask.
        if let (Evaluated::Ask(rules), Some(unattended)) = (&evaluated, current_unattended()) {
            // A hook can downgrade a pre-hook allow to ask. In that case the unattended
            // rules must explicitly authorize it; the earlier allow cannot leak through.
            let settled = if effect == "ask" {
                merge(&[rules, &unattended])
            } else {
                unattended
            };
            if (effect == "ask" || !input.resources.is_empty())
                && input
                    .resources
                    .iter()
                    .all(|r| evaluate(&input.action, r, &settled).effect == Effect::Allow)
            {
                return Some((Evaluated::Allow(rules.clone()), None));
            }
            let message = format!(
                "Permission {} needs approval, and nobody is present to give it",
                input.action
            );
            return Some((Evaluated::Deny(rules.clone()), Some(message)));
        }
        Some((evaluated, message))
    }

    fn request(input: &AssertInput) -> Request {
        Request {
            id: input.id.clone().unwrap_or_else(oc_schema::id::permission),
            session_id: input.session_id.clone(),
            action: input.action.clone(),
            resources: input.resources.clone(),
            save: input.save.clone(),
            metadata: input.metadata.clone(),
            source: row(&input.source),
            message: None,
        }
    }

    fn create(
        &self,
        request: Request,
        agent: Option<String>,
    ) -> oneshot::Receiver<Result<(), PermissionError>> {
        let (tx, rx) = oneshot::channel();
        if *self.closed.lock() {
            let _ = tx.send(Err(PermissionError::Declined));
            return rx;
        }
        // Registered before it is announced, so a reply that follows the event at once finds it (`pending.set`, then
        // `publish`).
        let event = serde_json::to_value(&request)
            .expect("serializing a plain derived type to JSON cannot fail");
        {
            let mut pending = self.pending.lock();
            // Upstream terminates duplicate pending IDs instead of replacing an
            // unanswered request (permission.ts `create`). Replacement could
            // orphan the original waiter and misroute a later user approval.
            assert!(
                !pending.contains_key(&request.id),
                "Duplicate pending permission ID: {}",
                request.id
            );
            pending.insert(request.id.clone(), Pending { request, agent, tx });
        }
        self.ctx.publish("permission.asked", event);
        rx
    }

    /// `assert`: Ok when allowed, waits for a reply when `ask`.
    pub async fn assert(&self, input: AssertInput) -> Result<(), PermissionError> {
        if *self.closed.lock() {
            return Err(PermissionError::Declined);
        }
        let Some((result, message)) = self.evaluate_hooked(&input).await else {
            return Err(PermissionError::Blocked {
                rules: vec![],
                permission: input.action.clone(),
                resources: input.resources.clone(),
                reason: Some(format!("Session not found: {}", input.session_id)),
            });
        };
        match result {
            Evaluated::Deny(rules) => Err(PermissionError::Blocked {
                rules: rules
                    .into_iter()
                    .filter(|r| wildcard::matches(&input.action, &r.action))
                    .collect(),
                permission: input.action.clone(),
                resources: input.resources.clone(),
                reason: message,
            }),
            Evaluated::Allow(_) => Ok(()),
            Evaluated::Ask(_) => {
                let mut request = Self::request(&input);
                request.message = message;
                let id = request.id.clone();
                let rx = self.create(request, input.agent.clone());
                let guard = PendingGuard { owner: self, id };
                let result = rx.await.unwrap_or(Err(PermissionError::Declined));
                drop(guard);
                result
            }
        }
    }

    /// `assertNotDenied`: fails only when the rules (or the `permission.evaluate` hook) deny;
    /// `ask` and `allow` both pass without creating a request.
    pub async fn assert_not_denied(&self, input: AssertInput) -> Result<(), PermissionError> {
        let Some((result, message)) = self.evaluate_hooked(&input).await else {
            return Err(PermissionError::Blocked {
                rules: vec![],
                permission: input.action.clone(),
                resources: input.resources.clone(),
                reason: Some(format!("Session not found: {}", input.session_id)),
            });
        };
        match result {
            Evaluated::Deny(rules) => Err(PermissionError::Blocked {
                rules: rules
                    .into_iter()
                    .filter(|r| wildcard::matches(&input.action, &r.action))
                    .collect(),
                permission: input.action.clone(),
                resources: input.resources.clone(),
                reason: message,
            }),
            Evaluated::Allow(_) | Evaluated::Ask(_) => Ok(()),
        }
    }

    /// `allows`: true only when the rules (and the `permission.evaluate` hook) already allow the
    /// request; never asks the user.
    /// The agent's and session's configured rules (no saved approvals); empty for an unknown session.
    pub fn configured_rules(&self, session_id: &str, agent: Option<&str>) -> Ruleset {
        self.ctx.configured(session_id, agent).unwrap_or_default()
    }

    pub async fn allows(&self, input: AssertInput) -> bool {
        if *self.closed.lock() {
            return false;
        }
        matches!(
            self.evaluate_hooked(&input).await,
            Some((Evaluated::Allow(_), _))
        )
    }

    /// `ask`: returns the request id and effect without waiting.
    pub async fn ask(&self, input: AssertInput) -> (String, Effect) {
        let mut request = Self::request(&input);
        let id = request.id.clone();
        if *self.closed.lock() {
            return (id, Effect::Deny);
        }
        let evaluated = self.evaluate_hooked(&input).await;
        if let Some((_, message)) = &evaluated {
            request.message = message.clone();
        }
        match evaluated.map(|(e, _)| e) {
            Some(Evaluated::Ask(_)) => {
                // Registration is the side effect; `ask` returns `Ask` now and the
                // reply arrives later through `reply`, so the receiver is dropped.
                drop(self.create(request, input.agent.clone()));
                (id, Effect::Ask)
            }
            Some(Evaluated::Allow(_)) => (id, Effect::Allow),
            _ => (id, Effect::Deny),
        }
    }

    /// `reply`. After an "always" reply with rules to save, every other pending request is
    /// re-evaluated like a new ask, including the `permission.evaluate` hook, and the ones now
    /// allowed are approved (`core/src/permission.ts` `reply`).
    pub async fn reply(
        &self,
        request_id: &str,
        reply: Reply,
        message: Option<String>,
    ) -> Result<(), String> {
        let publish = |sid: &str, rid: &str, r: &str| {
            self.ctx.publish(
                "permission.replied",
                serde_json::json!({"sessionID": sid, "requestID": rid, "reply": r}),
            )
        };
        let candidates: Vec<(String, AssertInput)> = {
            let mut pending = self.pending.lock();
            let Some(existing) = pending.shift_remove(request_id) else {
                return Err(request_id.to_string());
            };
            publish(
                &existing.request.session_id,
                &existing.request.id,
                reply_str(reply),
            );
            let fail = || match &message {
                Some(m) => PermissionError::Corrected {
                    feedback: m.clone(),
                },
                None => PermissionError::Declined,
            };
            if reply == Reply::Reject {
                let _ = existing.tx.send(Err(fail()));
                let same: Vec<String> = pending
                    .iter()
                    .filter(|(_, p)| p.request.session_id == existing.request.session_id)
                    // Only the asks of the same assistant message (2.3.1).
                    .filter(|(_, p)| {
                        p.request.source.as_ref().map(|s| &s.message_id)
                            == existing.request.source.as_ref().map(|s| &s.message_id)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for id in same {
                    if let Some(item) = pending.shift_remove(&id) {
                        publish(&item.request.session_id, &item.request.id, "reject");
                        let _ = item.tx.send(Err(fail()));
                    }
                }
                return Ok(());
            }
            let save = existing.request.save.clone().unwrap_or_default();
            if reply == Reply::Always && !save.is_empty() {
                self.ctx.save(
                    &existing.request.session_id,
                    &existing.request.action,
                    &save,
                );
            }
            let _ = existing.tx.send(Ok(()));
            if reply != Reply::Always || save.is_empty() {
                return Ok(());
            }
            pending
                .iter()
                .map(|(id, item)| {
                    (
                        id.clone(),
                        AssertInput {
                            id: Some(item.request.id.clone()),
                            session_id: item.request.session_id.clone(),
                            action: item.request.action.clone(),
                            resources: item.request.resources.clone(),
                            save: item.request.save.clone(),
                            metadata: item.request.metadata.clone(),
                            source: item.request.source.clone(),
                            agent: item.agent.clone(),
                        },
                    )
                })
                .collect()
        };
        for (id, input) in candidates {
            // A missing session is skipped (upstream catches `Session.NotFoundError`).
            if !matches!(
                self.evaluate_hooked(&input).await,
                Some((Evaluated::Allow(_), _))
            ) {
                continue;
            }
            // Still pending? It may have been answered or abandoned while the hook ran.
            let Some(item) = self.pending.lock().shift_remove(&id) else {
                continue;
            };
            publish(&item.request.session_id, &item.request.id, "always");
            let _ = item.tx.send(Ok(()));
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<Request> {
        self.pending
            .lock()
            .values()
            .map(|p| p.request.clone())
            .collect()
    }

    pub fn for_session(&self, session_id: &str) -> Vec<Request> {
        self.pending
            .lock()
            .values()
            .filter(|p| p.request.session_id == session_id)
            .map(|p| p.request.clone())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<Request> {
        self.pending.lock().get(id).map(|p| p.request.clone())
    }

    pub fn close(&self) {
        *self.closed.lock() = true;
        self.reject_where(|_| true);
    }

    /// Reject pending requests of the matching sessions (a location scope closing).
    pub fn reject_where(&self, mut matches: impl FnMut(&str) -> bool) {
        let drained: Vec<Pending> = {
            let mut pending = self.pending.lock();
            let ids: Vec<String> = pending
                .iter()
                .filter(|(_, p)| matches(&p.request.session_id))
                .map(|(k, _)| k.clone())
                .collect();
            ids.iter()
                .filter_map(|id| pending.shift_remove(id))
                .collect()
        };
        for item in drained {
            self.ctx.publish(
                "permission.replied",
                serde_json::json!({"sessionID": item.request.session_id, "requestID": item.request.id, "reply": "reject"}),
            );
            let _ = item.tx.send(Err(PermissionError::Declined));
        }
    }
}

struct PendingGuard<'a> {
    owner: &'a Permissions,
    id: String,
}
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.owner.pending.lock().shift_remove(&self.id);
    }
}

fn reply_str(r: Reply) -> &'static str {
    match r {
        Reply::Once => "once",
        Reply::Always => "always",
        Reply::Reject => "reject",
    }
}

#[allow(dead_code)]
type _Unused = HashMap<(), ()>;

#[cfg(test)]
mod tests;

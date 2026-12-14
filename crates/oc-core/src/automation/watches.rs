//! Event watches: authorizing, checking, expiring, and reconciling watch automations.

use std::sync::Arc;
use std::time::Duration;

use oc_schema::types::SessionInfo;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

use super::{AutomationError, Automations, Invocation, WatchError, event, matches_author, text};
use crate::automation::record::{CreateInput, Row, encode_trigger};
use crate::permission::AssertInput;

impl Automations {
    /// An event watch's creation checks (`create` with an `event` trigger): the session's current agent, the
    /// `opencode_watch_mcp_event` permission for the server, then the server's push event type and the trigger's
    /// arguments ([`event::resolve`] from now, its stream dropped right away).
    pub(super) async fn authorize_watch(
        &self,
        owner: &SessionInfo,
        invocation: &Invocation,
        input: &CreateInput,
        directory: &str,
    ) -> Result<(), AutomationError> {
        let env = self.env(owner, directory).await?;
        if !matches_author(owner, env.agent.as_ref().map(|a| a.id.as_str()), invocation) {
            return Err(AutomationError::Invalid(
                "Create the watch with the session's current agent".into(),
            ));
        }
        let app = self.app().ok_or(AutomationError::Declined)?;
        let server = input
            .trigger
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut metadata = Map::new();
        metadata.insert("automation".into(), json!(input.name));
        metadata.insert("trigger".into(), encode_trigger(&input.trigger));
        app.permissions
            .assert(AssertInput {
                id: None,
                session_id: invocation.session_id.clone(),
                action: "opencode_watch_mcp_event".into(),
                resources: vec![server.clone()],
                save: None,
                metadata: Some(metadata),
                source: Some(invocation.source.clone()),
                agent: Some(invocation.agent.clone()),
            })
            .await
            .map_err(AutomationError::from_permission)?;
        // Everything `resolve` fails with, the server not being configured included, is an invalid trigger.
        let events = self
            .mcp_events(directory, &server)
            .await
            .map_err(|e| match e {
                AutomationError::DirectoryNotFound(_) => e,
                other => AutomationError::Invalid(other.message()),
            })?;
        event::resolve(events, &encode_trigger(&input.trigger), None)
            .await
            .map(drop)
            .map_err(|e| AutomationError::Invalid(e.message().to_string()))
    }

    /// The MCP Events of `server` in the Location of `directory` (`mcp.events(server)` there).
    pub(super) async fn mcp_events(
        &self,
        directory: &str,
        server: &str,
    ) -> Result<Option<oc_mcp::events::Events>, AutomationError> {
        if !std::path::Path::new(directory).is_dir() {
            return Err(AutomationError::DirectoryNotFound(directory.to_string()));
        }
        let engine = self.runner()?;
        let location = engine
            .location(directory)
            .await
            .map_err(|_| AutomationError::DirectoryNotFound(directory.to_string()))?;
        let mcp = engine.mcp(&location).await;
        mcp.events(server)
            .await
            .map_err(|e| AutomationError::Other(e.to_string()))
    }

    /// `checkWatch(row, server)`: re-checks the original placement and the resource-specific grant before opening a
    /// stream or running an action.
    pub(super) async fn check_watch(&self, row: &Row, server: &str) -> Result<(), AutomationError> {
        let config = self.settings(&row.directory).await?;
        if !config.enabled {
            return Err(AutomationError::Invalid(
                "Event automations are disabled".into(),
            ));
        }
        let owner = row.session_id.as_deref().and_then(|id| self.existing(id));
        let Some(owner) = owner.filter(|o| {
            o.project_id == row.project_id
                && o.location.directory == row.directory
                && o.location.workspace_id.is_none()
        }) else {
            return Err(AutomationError::Invalid(
                "The session that authorized this watch moved or was deleted".into(),
            ));
        };
        let env = self.env(&owner, &row.directory).await?;
        let authorized = row
            .event_position
            .as_ref()
            .and_then(|p| p.get("agent"))
            .and_then(Value::as_str);
        let Some(agent) = env
            .agent
            .as_ref()
            .filter(|a| Some(a.id.as_str()) == authorized)
        else {
            return Err(AutomationError::Invalid(
                "The session agent that authorized this watch changed".into(),
            ));
        };
        let app = self.app().ok_or(AutomationError::Declined)?;
        let input = AssertInput {
            id: None,
            session_id: owner.id.clone(),
            action: crate::mcp::events::ACTION.into(),
            resources: vec![server.to_string()],
            save: None,
            metadata: None,
            source: None,
            agent: Some(agent.id.clone()),
        };
        let allow = vec![oc_schema::types::PermissionRule {
            action: crate::mcp::events::ACTION.into(),
            resource: server.to_string(),
            effect: oc_schema::types::Effect::Allow,
        }];
        crate::permission::unattended(allow, app.permissions.assert(input))
            .await
            .map_err(AutomationError::from_permission)
    }

    /// `expireWatch(row, now)`
    pub(super) fn expire_watch(&self, row: &Row, now: i64) {
        self.settle(
            row,
            &[
                ("status", text("done")),
                ("last_outcome", text("expired")),
                ("time_updated", Sql::Integer(now)),
            ],
            false,
        );
    }

    /// `event_position` with `cursor` (null allowed) over `position` and the current row's.
    pub(super) fn position_with(
        position: &Value,
        current: Option<&Value>,
        cursor: Option<&str>,
    ) -> Value {
        let mut out = position.as_object().cloned().unwrap_or_default();
        if let Some(Value::Object(current)) = current {
            for (k, v) in current {
                out.insert(k.clone(), v.clone());
            }
        }
        out.remove("id");
        out.insert("cursor".into(), json!(cursor));
        Value::Object(out)
    }

    /// Opens the watch's stream once and processes it until it fails or should stop (`open` in `watch`): `Ok` ends
    /// the watch quietly, an `Err` from `Failure::Disconnected` may reopen.
    pub(super) async fn watch_once(
        self: &Arc<Self>,
        id: &str,
        delivery: &tokio::sync::Mutex<()>,
        attempts: &mut u32,
        seen: &mut Vec<String>,
    ) -> Result<(), WatchError> {
        let row = self.find(id)?;
        if row.status != "active" || row.trigger_type() != "event" {
            return Ok(());
        }
        let trigger = row.trigger.clone();
        let server = trigger
            .get("server")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let now = self.clock.now();
        if row.expires_at.is_some_and(|e| now >= e) {
            self.expire_watch(&row, now);
            return Ok(());
        }
        self.check_watch(&row, &server).await?;
        let Some(position) = row.event_position.clone() else {
            return Err(AutomationError::Invalid("No authorized event watch".into()).into());
        };
        let cursor = position.get("cursor").map(|cursor| cursor.as_str());
        let events = self.mcp_events(&row.directory, &server).await?;
        let mut source = event::resolve(events, &trigger, cursor).await?;
        loop {
            let message = source.next().await?;
            let _delivering = delivery.lock().await;
            let current = self.find(id)?;
            let at = self.clock.now();
            if current.status != "active" || !self.claim_leader(at) {
                return Ok(());
            }
            if current.expires_at.is_some_and(|e| at >= e) {
                self.expire_watch(&current, at);
                return Ok(());
            }
            self.check_watch(&current, &server).await?;
            let oc_mcp::events::EventMessage::Event {
                event_id,
                name,
                timestamp,
                data,
                cursor,
            } = message
            else {
                let position = Self::position_with(
                    &position,
                    current.event_position.as_ref(),
                    message.cursor(),
                );
                self.settle(
                    &current,
                    &[("event_position", Sql::Text(position.to_string()))],
                    false,
                );
                *attempts = 0;
                continue;
            };
            *attempts = 0;
            if seen.iter().any(|seen_id| seen_id == &event_id) {
                let position = Self::position_with(
                    &position,
                    current.event_position.as_ref(),
                    cursor.as_deref(),
                );
                self.settle(
                    &current,
                    &[("event_position", Sql::Text(position.to_string()))],
                    false,
                );
                continue;
            }
            seen.push(event_id.clone());
            if seen.len() > 100 {
                seen.remove(0);
            }
            let message = event::Message {
                event_id,
                name,
                timestamp,
                data,
                cursor,
            };
            self.run_action(&current, at, Some(&message), false).await?;
            if self.find(id)?.status != "active" {
                return Ok(());
            }
        }
    }

    /// `watch(id, expires)`: follows one event automation until it is paused, done or removed, or this process loses
    /// the lease. A broken stream reopens from the last committed cursor up to three times in a row (1, 2 and 4 s
    /// later); any other failure pauses the automation with the reason. Expiry stops admission, but cannot cut a
    /// delivery between its inbox write and cursor commit.
    pub(super) async fn watch(self: Arc<Self>, id: String, expires: Option<i64>) {
        let delivery = tokio::sync::Mutex::new(());
        let open = async {
            let mut attempts = 0u32;
            let mut seen = Vec::new();
            loop {
                match self
                    .watch_once(&id, &delivery, &mut attempts, &mut seen)
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(WatchError::Disconnected(message)) => {
                        if attempts >= 3 {
                            return Err(AutomationError::Other(message));
                        }
                        tokio::time::sleep(Duration::from_secs(1 << attempts)).await;
                        attempts += 1;
                    }
                    Err(WatchError::Failed(error)) => return Err(error),
                }
            }
        };
        let result = match expires {
            None => open.await,
            Some(expires) => {
                let wait = Duration::from_millis((expires - self.clock.now()).max(0) as u64);
                tokio::select! {
                    result = open => result,
                    _ = async {
                        tokio::time::sleep(wait).await;
                        let _delivering = delivery.lock().await;
                        if let Ok(row) = self.find(&id) {
                            self.expire_watch(&row, self.clock.now());
                        }
                    } => Ok(()),
                }
            }
        };
        let Err(error) = result else { return };
        if matches!(error, AutomationError::NotFound(_)) {
            return;
        }
        if let Ok(row) = self.find(&id)
            && row.status == "active"
        {
            let reason: String = error.message().chars().take(1024).collect();
            self.pause_with(&row, self.clock.now(), &reason);
        }
    }

    /// `reconcileWatches`: the lease/doorbell loop also sees changes from other processes; it never polls a producer
    /// for events. Returns how many watches are active.
    pub(super) fn reconcile_watches(self: &Arc<Self>) -> usize {
        let active: Vec<(String, Option<i64>)> = self
            .db
            .with(|c| {
                let mut stmt = c.prepare("SELECT id, expires_at FROM automation WHERE status = 'active' AND next_due_at IS NULL")?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        let mut watches = self.watches.lock();
        watches.retain(|id, watch| {
            let keep = active.iter().any(|(a, _)| a == id);
            if !keep {
                watch.abort();
            }
            keep
        });
        for (id, expires) in &active {
            if watches.get(id).is_none_or(|w| w.is_finished()) {
                watches.insert(
                    id.clone(),
                    tokio::spawn(self.clone().watch(id.clone(), *expires)),
                );
            }
        }
        active.len()
    }
}

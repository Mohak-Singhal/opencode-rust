//! The plugin KV and one location's plugin instance with its status reporting.

use std::sync::{Arc, Weak};

use oc_ai::credentials::Integrations;
use parking_lot::RwLock;
use serde_json::Value;
use tokio::sync::watch;

use super::catalog::{CATALOG_KEY, Catalog, from_claude, price_source};
use super::probe::{self, ProbeResult};
use super::{ClaudeAgent, PLUGIN_ID, PROVIDER_ID, State, problem, process, sessions, transcripts};

/// The plugin's KV (`ctx.storage`, namespace of `opencode.provider.claude-agent`).
pub struct Kv {
    db: oc_storage::Database,
    namespace: String,
}

impl Kv {
    pub fn new(db: oc_storage::Database) -> Kv {
        let hex: String = PLUGIN_ID
            .encode_utf16()
            .map(|u| format!("{u:04x}"))
            .collect();
        Kv {
            db,
            namespace: format!("plugin:{hex}:"),
        }
    }
}

#[async_trait::async_trait]
impl sessions::Storage for Kv {
    async fn get(&self, key: &str) -> Option<Value> {
        self.db
            .kv_get(&format!("{}{key}", self.namespace))
            .ok()
            .flatten()
    }
    async fn set(&self, key: &str, value: Value) {
        if let Err(error) = self.db.kv_set(&format!("{}{key}", self.namespace), &value) {
            tracing::warn!(%error, key, "failed to save Claude Agent state");
        }
    }
    async fn remove(&self, key: &str) {
        if let Err(error) = self.db.kv_remove(&format!("{}{key}", self.namespace)) {
            tracing::warn!(%error, key, "failed to remove Claude Agent state");
        }
    }
    async fn remove_prefix(&self, prefix: &str) {
        let full = format!("{}{prefix}", self.namespace);
        let mut after = None;
        loop {
            let Ok((rows, next)) = self.db.kv_scan(&full, after.as_deref(), Some(1000)) else {
                return;
            };
            if rows.is_empty() {
                return;
            }
            for (key, _) in rows {
                if let Err(error) = self.db.kv_remove(&key) {
                    tracing::warn!(%error, %key, "failed to remove Claude Agent state prefix item");
                }
            }
            let Some(next) = next else { return };
            after = Some(next);
        }
    }
}

/// One location's plugin instance.
pub struct Location {
    pub(super) key: String,
    pub(super) integrations: Arc<Integrations>,
    pub(super) state: watch::Sender<State>,
    pub(super) catalog: RwLock<Catalog>,
    pub(super) refreshing: tokio::sync::Mutex<()>,
    /// Models a chat reported without a context size that a full check already ran for (`checked`).
    pub(super) checked: parking_lot::Mutex<std::collections::HashSet<String>>,
    pub(super) owner: Weak<ClaudeAgent>,
}

impl sessions::Reporter for Location {
    fn missing(&self) {
        self.report(State::Missing);
    }
    /// A chat's own process reported (`fromChat`).
    fn ready(&self, probe: ProbeResult) {
        self.report_from(State::Ready(probe), true);
    }
}

impl Location {
    /// `status.report(next)` (and the state's subscribers: the connection status and the catalog).
    pub fn report(&self, next: State) {
        self.report_from(next, false);
    }

    /// [`Location::report`]; `from_chat` when a chat's own process found `next` as it started.
    fn report_from(&self, next: State, from_chat: bool) {
        self.state.send_replace(next.clone());
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let me = owner.location(&self.key);
        tokio::spawn(async move {
            let Some(me) = me else { return };
            me.changed(&owner, next, from_chat).await;
        });
    }

    async fn changed(self: &Arc<Self>, owner: &Arc<ClaudeAgent>, state: State, from_chat: bool) {
        if state == State::Checking {
            return;
        }
        // The connection's problem, if any.
        if let Ok(Some(connection)) = self.integrations.active(PROVIDER_ID).await
            && self
                .integrations
                .set_status(PROVIDER_ID, &connection, problem(&state))
            && let Some(plugins) = owner.plugins.upgrade()
        {
            plugins.integrations_changed(&self.key);
        }
        let State::Ready(probe) = state else { return };
        let base_url = owner
            .connection(&self.key)
            .into_iter()
            .find(|(k, _)| k == "ANTHROPIC_BASE_URL")
            .map(|(_, v)| v)
            .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok());
        let next = {
            let current = self.catalog.read();
            Catalog {
                price_source: price_source(&probe.account, base_url.as_deref()),
                models: from_claude(&probe.models, &current.models),
            }
        };
        // A freshly started process reports its models without context sizes, which only the full check finds: run it
        // once per such model, so the model doesn't fall back to the default window.
        let unknown: Vec<String> = {
            let checked = self.checked.lock();
            next.models
                .iter()
                .filter(|m| m.context_window.is_none() && !checked.contains(&m.id))
                .map(|m| m.id.clone())
                .collect()
        };
        if from_chat && !unknown.is_empty() {
            self.checked.lock().extend(unknown);
            let (me, owner) = (self.clone(), owner.clone());
            tokio::spawn(async move { me.refresh(&owner).await });
        }
        if serde_json::to_string(&next).ok() == serde_json::to_string(&*self.catalog.read()).ok() {
            return;
        }
        *self.catalog.write() = next.clone();
        sessions::Storage::set(
            &Kv::new(owner.db.clone()),
            CATALOG_KEY,
            serde_json::to_value(&next).unwrap_or(Value::Null),
        )
        .await;
        owner.provider_reload(&self.key);
    }

    /// `status.refresh()`: serialized, so a reconnect checks again after startup rather than racing it.
    pub async fn refresh(&self, owner: &Arc<ClaudeAgent>) {
        let _permit = self.refreshing.lock().await;
        let io = transcripts::RealIo::new(owner.plugins.clone());
        let Some(executable) = sessions::Io::which(&io) else {
            self.report(State::Missing);
            return;
        };
        let env = sessions::base_env(sessions::Io::env(&io), &owner.connection(&self.key));
        let bun = if process::is_script(&executable) {
            sessions::Io::bun(&io).await
        } else {
            None
        };
        let options = process::Options {
            executable,
            bun,
            cwd: None,
            env,
            model: None,
            effort: None,
            resume: None,
            session_id: None,
            include_partial_messages: false,
            persist: false,
            native_tools: vec![],
            max_turns: None,
            thinking_disabled: false,
            system: process::SystemPrompt::Default,
            hooks: None,
            tools: None,
        };
        let next = match probe::run(options).await {
            Ok(probe) => State::Ready(probe),
            Err(message) => {
                tracing::warn!(cause = %message, "Claude Code login check failed");
                State::Failed(message)
            }
        };
        self.report(next);
    }

    pub fn catalog(&self) -> Catalog {
        self.catalog.read().clone()
    }

    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }
}

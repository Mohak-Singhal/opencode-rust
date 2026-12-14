//! The ports a session registry runs against: process IO, key-value storage, reporting and request context.

use super::super::probe::ProbeResult;
use async_trait::async_trait;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// A forked transcript (`ClaudeFork.Result`).
#[derive(Debug, Clone)]
pub struct Fork {
    pub session_id: String,
    pub messages: HashMap<String, String>,
}

/// Everything that reaches outside opencode (`ClaudeIO.Interface`).
#[async_trait]
pub trait Io: Send + Sync {
    fn which(&self) -> Option<String>;
    /// The environment before our isolation settings.
    fn env(&self) -> BTreeMap<String, String>;
    /// The Bun binary that runs script executables.
    async fn bun(&self) -> Option<PathBuf> {
        None
    }
    async fn session_exists(
        &self,
        session_id: &str,
        config_dir: Option<&str>,
    ) -> Result<bool, String>;
    async fn fork(
        &self,
        session_id: &str,
        message_id: &str,
        config_dir: Option<&str>,
    ) -> Result<Option<Fork>, String>;
    async fn remove(&self, session_id: &str, config_dir: Option<&str>) -> Result<(), String>;
}

/// The plugin KV (`ctx.storage`).
#[async_trait]
pub trait Storage: Send + Sync {
    async fn get(&self, key: &str) -> Option<Value>;
    async fn set(&self, key: &str, value: Value);
    async fn remove(&self, key: &str);
    async fn remove_prefix(&self, prefix: &str);
}

/// What a chat's own process found (`ClaudeStatus.report`).
pub trait Reporter: Send + Sync {
    fn missing(&self);
    fn ready(&self, probe: ProbeResult);
}

/// The location a request runs for.
#[derive(Clone)]
pub struct Context {
    pub io: Arc<dyn Io>,
    pub storage: Arc<dyn Storage>,
    pub reporter: Arc<dyn Reporter>,
    pub directory: String,
}

/// Event sink of a claude-agent session request.
pub type EmitFn = dyn FnMut(&Value) + Send + Sync;

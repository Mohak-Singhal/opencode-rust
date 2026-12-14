//! Permission request, reply, error and input types, and the context the permissions read from.

use oc_config::permission_policy::Policy as PermissionPolicy;
use oc_schema::types::{PermissionRule, Ruleset};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub id: String,
}

/// `Permission.Request` (ephemeral).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub action: String,
    pub resources: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reply {
    Once,
    Always,
    Reject,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum PermissionError {
    #[error("{}", reason.clone().unwrap_or_else(|| format!("Permission denied: {permission}")))]
    Blocked {
        rules: Ruleset,
        permission: String,
        resources: Vec<String>,
        reason: Option<String>,
    },
    #[error("{feedback}")]
    Corrected { feedback: String },
    #[error("The user declined this tool call")]
    Declined,
}

#[derive(Debug, Clone)]
pub struct AssertInput {
    pub id: Option<String>,
    pub session_id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub save: Option<Vec<String>>,
    pub metadata: Option<serde_json::Map<String, Value>>,
    pub source: Option<Source>,
    pub agent: Option<String>,
}

/// What the permission service needs from the rest of core.
pub trait PermissionContext: Send + Sync {
    /// Agent + session rules (`configured`), or `None` if the session does not exist.
    fn configured(&self, session_id: &str, agent: Option<&str>) -> Option<Ruleset>;
    /// Composable agent/session layers. Existing contexts can keep implementing `configured`;
    /// production contexts may preserve the original layers instead of flattening them.
    fn configured_policy(&self, session_id: &str, agent: Option<&str>) -> Option<PermissionPolicy> {
        self.configured(session_id, agent)
            .map(|rules| PermissionPolicy::from_rules(&rules))
    }
    /// Saved "always" rules for the project of `session_id`.
    fn saved(&self, session_id: &str) -> Vec<PermissionRule>;
    /// Save "always" rules for the project of `session_id`.
    fn save(&self, session_id: &str, action: &str, resources: &[String]);
    fn publish(&self, kind: &str, data: Value);
    /// `permission.evaluate` plugin hook: returns the (possibly mutated) event.
    fn evaluate_hook(
        &self,
        _session_id: &str,
        event: Value,
    ) -> futures::future::BoxFuture<'static, Value> {
        Box::pin(async move { event })
    }
}

//! Integrations: methods, connections, credential resolution and connect attempts
//! (`packages/schema/src/integration.ts`, `packages/core/src/integration.ts`, `integration/connection.ts`).

use super::form::{self, FormAnswer};
use super::store::{CreateCredential, CredentialStore, CredentialUpdate, unique_label};
use super::{Clock, Credential, CredentialValue, EnvSource, Metadata, OAuthValue};
use async_trait::async_trait;
use indexmap::IndexMap;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

mod attempts;
mod command;
mod connections;
mod methods;
mod oauth;
mod oauth_flow;
mod resolve;

pub use attempts::{Attempt, AttemptStatus, AttemptTime, CommandAttempt, CommandAttemptStatus};
pub use connections::{
    ConnectionInfo, ConnectionStatus, IntegrationInfo, IntegrationRef, connection_key,
};
pub use methods::{Method, OAuthMethodInfo};
pub use oauth::{AttemptMode, AuthorizeResult, OAuthCallback, OAuthMethod, SubmitFn};

/// Pending attempt lifetime (`attemptLifetime`).
pub const ATTEMPT_LIFETIME_MS: u64 = 10 * 60_000;
/// Terminal attempts are kept this long (`terminalRetention`).
pub const TERMINAL_RETENTION_MS: u64 = 60_000;
/// Scrubber period (`scrubInterval`).
pub const SCRUB_INTERVAL_MS: u64 = 30_000;
/// OAuth credentials are refreshed on resolve when they expire within this window.
pub const REFRESH_WINDOW_MS: u64 = 5 * 60_000;

/// `Credential.expiring`: whether an access token is due for a refresh. `expires` 0 means the issuer gave no
/// lifetime, so it never is (2.2.7).
pub fn expiring(value: &OAuthValue, now: u64) -> bool {
    value.expires != 0 && value.expires <= now + REFRESH_WINDOW_MS
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Error raised by provider flows (an `Error` with a message).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FlowError {
    pub message: String,
}

impl FlowError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub type FlowResult<T> = Result<T, FlowError>;

/// Integration errors.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum IntegrationError {
    /// `Integration.Authorization`: message = cause message or `"Authorization failed"`.
    #[error("{0}")]
    Authorization(String),
    /// `Integration.CodeRequired`.
    #[error("Authorization code required")]
    CodeRequired { attempt_id: String },
    /// `Integration.AttemptNotFound`.
    #[error("Attempt not found: {attempt_id}")]
    AttemptNotFound {
        integration_id: String,
        attempt_id: String,
    },
    /// Programming/storage errors (upstream defects).
    #[error("{0}")]
    Defect(String),
}

impl IntegrationError {
    /// `AuthorizationError` from a cause message (empty → `"Authorization failed"`).
    pub fn authorization(message: impl Into<String>) -> Self {
        let message = message.into();
        Self::Authorization(if message.is_empty() {
            "Authorization failed".into()
        } else {
            message
        })
    }

    pub fn tag(&self) -> &'static str {
        match self {
            Self::Authorization(_) => "Integration.Authorization",
            Self::CodeRequired { .. } => "Integration.CodeRequired",
            Self::AttemptNotFound { .. } => "Integration.AttemptNotFound",
            Self::Defect(_) => "Defect",
        }
    }
}

fn defect(error: impl std::fmt::Display) -> IntegrationError {
    IntegrationError::Defect(error.to_string())
}

/// Browser/interactive code callback of a pending OAuth attempt.
type CodeCallback = dyn FnOnce(String) -> BoxFuture<FlowResult<OAuthValue>> + Send;

enum OAuthAttempt {
    Pending {
        completing: bool,
        persisting: bool,
        mode: AttemptMode,
        code_callback: Option<Box<CodeCallback>>,
        submit: Option<SubmitFn>,
        integration_id: String,
        method_id: String,
        label: Option<String>,
        scope: CancellationToken,
        time: AttemptTime,
    },
    Terminal(Terminal),
}

struct Terminal {
    status: TerminalStatus,
    integration_id: String,
    message: Option<String>,
    remove_at: u64,
    time: AttemptTime,
}

#[derive(Clone, Copy, PartialEq)]
enum TerminalStatus {
    Complete,
    Failed,
    Expired,
}

enum CommandAttemptState {
    Pending {
        integration_id: String,
        label: Option<String>,
        message: Option<String>,
        persisting: bool,
        scope: CancellationToken,
        time: AttemptTime,
    },
    Terminal(Terminal),
}

/// Integration registry events.
#[derive(Debug, Clone, PartialEq)]
pub enum IntegrationEvent {
    /// `integration.updated`
    Updated,
}

struct Entry {
    reference: IntegrationRef,
    methods: Vec<Method>,
    oauth: HashMap<String, Arc<dyn OAuthMethod>>,
}

impl Entry {
    fn new(id: &str) -> Self {
        Self {
            reference: IntegrationRef {
                id: id.into(),
                name: id.into(),
                metadata: None,
            },
            methods: Vec::new(),
            oauth: HashMap::new(),
        }
    }
}

/// `Duration.format`: whole seconds as `"30s"`, otherwise milliseconds.
fn format_duration(duration: std::time::Duration) -> String {
    if duration.subsec_millis() == 0 && duration.as_secs() > 0 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

/// The refresh operation of [`Integrations::refresh_locked`] (`Credential.refresh`): the row is read again under the
/// lock, and if it is no longer stale another caller already refreshed it. If the row changes while the refresh
/// runs, the stored row wins.
async fn refresh_stored(
    store: &Arc<dyn CredentialStore>,
    clock: &Clock,
    id: &str,
    implementation: Arc<dyn OAuthMethod>,
    timeout: std::time::Duration,
) -> Result<Option<CredentialValue>, String> {
    let Some(current) = store.get(id).await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let Some(oauth) = current.value.as_oauth() else {
        return Ok(None);
    };
    if !expiring(&oauth, clock()) {
        tracing::info!(
            credentialID = id,
            reason = "already_refreshed",
            "credential refresh skipped"
        );
        return Ok(Some(current.value));
    }
    let value = tokio::time::timeout(timeout, implementation.refresh(oauth.clone()))
        .await
        .map_err(|_| format!("Operation timed out after '{}'", format_duration(timeout)))?
        .map_err(|e| e.message)?
        .into_value();
    let Some(latest) = store.get(id).await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let Some(stored) = latest.value.as_oauth() else {
        return Ok(None);
    };
    if stored.access != oauth.access || stored.refresh != oauth.refresh {
        tracing::warn!(
            credentialID = id,
            reason = "changed_meanwhile",
            "credential refresh discarded"
        );
        return Ok(Some(latest.value));
    }
    store
        .update(
            id,
            CredentialUpdate {
                label: None,
                value: Some(value.clone()),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(value))
}

/// The integration service (`Integration.Interface`): registry, connections, OAuth and command attempts.
pub struct Integrations {
    store: Arc<dyn CredentialStore>,
    env: EnvSource,
    clock: Clock,
    registry: RwLock<IndexMap<String, Entry>>,
    revision: Mutex<u64>,
    attempts: Mutex<HashMap<String, OAuthAttempt>>,
    command_attempts: Mutex<HashMap<String, CommandAttemptState>>,
    statuses: Mutex<HashMap<String, ConnectionStatus>>,
    events: broadcast::Sender<IntegrationEvent>,
    /// Root of the cross-process file locks around OAuth refreshes (`<state>/locks`); unset, refreshes are
    /// coordinated within this process only.
    lock_root: Mutex<Option<std::path::PathBuf>>,
    /// How long one OAuth refresh may take ([`REFRESH_TIMEOUT`]).
    refresh_timeout: Mutex<std::time::Duration>,
}

/// A credential refresh in flight, shared by every caller for the same credential (`Credential.lock`).
type PendingRefresh = futures::future::Shared<
    futures::future::BoxFuture<'static, Result<Option<CredentialValue>, String>>,
>;

/// Refreshes in flight by credential id. The credential store is global, so the coordination is too: the
/// operation belongs to the process, not to the first location or session waiting for it.
static PENDING_REFRESHES: once_cell::sync::Lazy<Mutex<HashMap<String, PendingRefresh>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

/// How long one OAuth refresh may take.
pub const REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Options for [`Integrations::connect_oauth`].
#[derive(Debug, Clone, Default)]
pub struct OAuthConnect {
    pub integration_id: String,
    pub method_id: String,
    pub answer: Option<FormAnswer>,
    pub label: Option<String>,
}

impl Integrations {
    pub fn new(store: Arc<dyn CredentialStore>) -> Arc<Self> {
        Self::with(store, super::process_env(), super::system_clock())
    }

    pub fn with(store: Arc<dyn CredentialStore>, env: EnvSource, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            store,
            env,
            clock,
            registry: RwLock::new(IndexMap::new()),
            revision: Mutex::new(0),
            attempts: Mutex::new(HashMap::new()),
            command_attempts: Mutex::new(HashMap::new()),
            statuses: Mutex::new(HashMap::new()),
            events: broadcast::channel(64).0,
            lock_root: Mutex::new(None),
            refresh_timeout: Mutex::new(REFRESH_TIMEOUT),
        })
    }

    /// Change the refresh time limit (tests).
    pub fn set_refresh_timeout(&self, timeout: std::time::Duration) {
        *self.refresh_timeout.lock() = timeout;
    }

    /// Coordinate OAuth refreshes with other processes sharing the database through file locks under `root`
    /// (`credential-refresh:<id>`, interoperable with upstream's `EffectFlock`).
    pub fn set_lock_root(&self, root: Option<std::path::PathBuf>) {
        *self.lock_root.lock() = root;
    }

    pub fn store(&self) -> &Arc<dyn CredentialStore> {
        &self.store
    }

    pub fn subscribe(&self) -> broadcast::Receiver<IntegrationEvent> {
        self.events.subscribe()
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    fn changed(&self) {
        *self.revision.lock() += 1;
        let _ = self.events.send(IntegrationEvent::Updated);
    }

    /// Revision of integration definitions.
    pub fn revision(&self) -> u64 {
        *self.revision.lock()
    }

    // ---- registry editing (`Editor`) --------------------------------------------------------

    /// Creates (if needed) and edits an integration's ref; the id is kept.
    pub fn update(&self, id: &str, edit: impl FnOnce(&mut IntegrationRef)) {
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(id.to_string())
                .or_insert_with(|| Entry::new(id));
            edit(&mut entry.reference);
            entry.reference.id = id.to_string();
        }
        self.changed();
    }

    pub fn remove(&self, id: &str) {
        self.registry.write().shift_remove(id);
        self.changed();
    }

    pub fn refs(&self) -> Vec<IntegrationRef> {
        self.registry
            .read()
            .values()
            .map(|e| e.reference.clone())
            .collect()
    }

    pub fn methods(&self, integration_id: &str) -> Vec<Method> {
        self.registry
            .read()
            .get(integration_id)
            .map(|e| e.methods.clone())
            .unwrap_or_default()
    }

    /// Registers (or replaces) a non-OAuth method.
    pub fn register_method(&self, integration_id: &str, method: Method) {
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(integration_id.to_string())
                .or_insert_with(|| Entry::new(integration_id));
            match entry.methods.iter().position(|m| m.same_slot(&method)) {
                Some(index) => entry.methods[index] = method,
                None => entry.methods.push(method),
            }
        }
        self.changed();
    }

    /// Registers (or replaces) an OAuth method with its implementation.
    pub fn register_oauth(&self, implementation: Arc<dyn OAuthMethod>) {
        let integration_id = implementation.integration_id();
        let info = implementation.info();
        let method = info.method();
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(integration_id.clone())
                .or_insert_with(|| Entry::new(&integration_id));
            match entry.methods.iter().position(|m| m.same_slot(&method)) {
                Some(index) => entry.methods[index] = method,
                None => entry.methods.push(method),
            }
            entry.oauth.insert(info.id, implementation);
        }
        self.changed();
    }

    pub fn remove_method(&self, integration_id: &str, method: &Method) {
        {
            let mut registry = self.registry.write();
            let Some(entry) = registry.get_mut(integration_id) else {
                return;
            };
            if let Some(index) = entry.methods.iter().position(|m| m.same_slot(method)) {
                entry.methods.remove(index);
            }
            if let Method::Oauth { id, .. } = method {
                entry.oauth.remove(id);
            }
        }
        self.changed();
    }

    fn implementation(
        &self,
        integration_id: &str,
        method_id: &str,
    ) -> Option<Arc<dyn OAuthMethod>> {
        self.registry
            .read()
            .get(integration_id)
            .and_then(|e| e.oauth.get(method_id).cloned())
    }

    // ---- projection ------------------------------------------------------------------------

    /// Stored credentials (newest selection first) then env connections whose variable is set.
    fn resolve_connections(&self, methods: &[Method], saved: &[Credential]) -> Vec<ConnectionInfo> {
        let mut out: Vec<ConnectionInfo> = saved
            .iter()
            .rev()
            .map(|c| ConnectionInfo::Credential {
                id: c.id.clone(),
                label: c.label.clone(),
                method: c.value.kind().into(),
                status: None,
            })
            .collect();
        for method in methods {
            if let Method::Env { names } = method {
                for name in names {
                    if (self.env)(name).is_some_and(|v| !v.is_empty()) {
                        out.push(ConnectionInfo::Env {
                            name: name.clone(),
                            status: None,
                        });
                    }
                }
            }
        }
        out
    }

    fn status_key(integration_id: &str, connection: &ConnectionInfo) -> String {
        format!("{integration_id}:{}", connection.key())
    }

    fn project(
        &self,
        reference: &IntegrationRef,
        methods: Vec<Method>,
        connections: Vec<ConnectionInfo>,
    ) -> IntegrationInfo {
        let statuses = self.statuses.lock();
        IntegrationInfo {
            id: reference.id.clone(),
            name: reference.name.clone(),
            metadata: reference.metadata.clone(),
            methods,
            connections: connections
                .into_iter()
                .map(|connection| {
                    match statuses
                        .get(&Self::status_key(&reference.id, &connection))
                        .cloned()
                    {
                        None => connection,
                        Some(status) => match connection {
                            ConnectionInfo::Credential {
                                id, label, method, ..
                            } => ConnectionInfo::Credential {
                                id,
                                label,
                                method,
                                status: Some(status),
                            },
                            ConnectionInfo::Env { name, .. } => ConnectionInfo::Env {
                                name,
                                status: Some(status),
                            },
                        },
                    }
                })
                .collect(),
        }
    }
}

/// `String.prototype.localeCompare` (see [`oc_schema::collate`]).
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    oc_schema::collate::locale_compare(a, b)
}

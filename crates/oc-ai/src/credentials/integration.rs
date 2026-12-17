use super::form::FormAnswer;
use super::store::{CredentialStore, CredentialUpdate};
use super::{Clock, Credential, CredentialValue, EnvSource, OAuthValue};
use indexmap::IndexMap;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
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
pub use oauth::{
    AttemptMode, AuthorizeResult, OAuthCallback, OAuthMethod, SharedIdentity, SubmitFn,
};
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
    force_access: Option<String>,
) -> Result<Option<CredentialValue>, String> {
    let Some(current) = store.get(id).await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let Some(oauth) = current.value.as_oauth() else {
        return Ok(None);
    };
    // `stale`: expiring soon, or (forced refresh) still holding the rejected access token.
    let stale = match &force_access {
        Some(rejected) => oauth.access == *rejected,
        None => expiring(&oauth, clock()),
    };
    if !stale {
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
/// `String.prototype.localeCompare` (see [`oc_schema::collate`]).
pub fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    oc_schema::collate::locale_compare(a, b)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::store::{CreateCredential, CredentialStore, MemoryCredentialStore};
    use crate::credentials::{CredentialValue, form::FormAnswer};
    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    struct FakeShared;

    #[async_trait]
    impl OAuthMethod for FakeShared {
        fn integration_id(&self) -> String {
            "acme-gateway".into()
        }
        fn info(&self) -> OAuthMethodInfo {
            OAuthMethodInfo::new("identity:acme", "Sign in with Acme SSO")
        }
        async fn authorize(
            &self,
            _answer: FormAnswer,
            _scope: CancellationToken,
        ) -> FlowResult<AuthorizeResult> {
            unreachable!()
        }
        fn shared_identity(&self) -> Option<SharedIdentity> {
            Some(SharedIdentity {
                integration_id: "identity:acme".into(),
                name: "Acme SSO".into(),
            })
        }
        fn shared_status(&self, _value: &CredentialValue) -> Option<ConnectionStatus> {
            Some(ConnectionStatus::needs_auth("The sign-in expired", None))
        }
    }

    #[tokio::test]
    async fn shared_sign_in_lists_first_with_experimental() {
        let store = MemoryCredentialStore::shared();
        let integrations = Integrations::new(store.clone());
        integrations.register_oauth_first(Arc::new(FakeShared));
        let shared = store
            .create(CreateCredential::new(
                "identity:acme",
                CredentialValue::Oauth {
                    method_id: "oidc".into(),
                    refresh: "r".into(),
                    access: "a".into(),
                    expires: 1,
                    metadata: None,
                },
            ))
            .await
            .unwrap();
        store
            .create(CreateCredential::new(
                "acme-gateway",
                CredentialValue::Key {
                    key: "own-key".into(),
                    metadata: None,
                },
            ))
            .await
            .unwrap();

        let info = integrations.get("acme-gateway").await.unwrap().unwrap();
        assert_eq!(info.connections.len(), 2);
        let ConnectionInfo::Credential {
            id,
            status,
            experimental,
            ..
        } = &info.connections[0]
        else {
            panic!("shared connection first");
        };
        assert_eq!(id, &shared.id);
        assert_eq!(
            experimental.as_ref().and_then(|e| e.identity.as_deref()),
            Some("Acme SSO")
        );
        assert_eq!(status.as_ref().unwrap().message, "The sign-in expired");
        // The shared sign-in is the active connection.
        let active = integrations.active("acme-gateway").await.unwrap().unwrap();
        assert_eq!(active.key(), format!("credential:{}", shared.id));
        // Serialized shape carries experimental.identity.
        let json = info.connections[0].to_json();
        assert_eq!(json["experimental"]["identity"], "Acme SSO");
    }
}
mod split1;

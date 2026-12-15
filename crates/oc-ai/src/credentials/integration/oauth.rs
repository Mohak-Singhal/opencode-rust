//! The OAuth implementation contract: attempt modes, callbacks, authorize results and [`OAuthMethod`].

use super::methods::OAuthMethodInfo;
use super::{BoxFuture, FlowResult};
use crate::credentials::OAuthValue;
use crate::credentials::form::FormAnswer;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptMode {
    Auto,
    Code,
}

/// How an authorization finishes: `auto` runs in the background right away; `code` waits for
/// `oauth.complete {code}`.
pub enum OAuthCallback {
    Auto(BoxFuture<FlowResult<OAuthValue>>),
    Code(Box<dyn FnOnce(String) -> BoxFuture<FlowResult<OAuthValue>> + Send>),
}

/// Hands an `auto` callback the redirect URL a user pasted, for when the browser cannot reach this machine. `Err`
/// carries the message; the attempt still settles through its callback.
pub type SubmitFn = Arc<dyn Fn(String) -> BoxFuture<Result<(), String>> + Send + Sync>;

/// Result of `authorize(answer)` (`OAuthAuthorization`).
pub struct AuthorizeResult {
    pub url: String,
    pub instructions: String,
    /// Epoch ms; the attempt expires at `expires_at ?? created + 10 min`.
    pub expires_at: Option<u64>,
    pub callback: OAuthCallback,
    /// `auto` only: the attempt also accepts the pasted redirect URL as its `code` (`paste: true`).
    pub submit: Option<SubmitFn>,
}

impl AuthorizeResult {
    pub fn auto<F>(url: impl Into<String>, instructions: impl Into<String>, callback: F) -> Self
    where
        F: Future<Output = FlowResult<OAuthValue>> + Send + 'static,
    {
        Self {
            url: url.into(),
            instructions: instructions.into(),
            expires_at: None,
            callback: OAuthCallback::Auto(Box::pin(callback)),
            submit: None,
        }
    }

    /// An `auto` authorization that also accepts the redirect URL pasted from the browser.
    pub fn with_submit(mut self, submit: SubmitFn) -> Self {
        self.submit = Some(submit);
        self
    }

    pub fn mode(&self) -> AttemptMode {
        match self.callback {
            OAuthCallback::Auto(_) => AttemptMode::Auto,
            OAuthCallback::Code(_) => AttemptMode::Code,
        }
    }

    /// Awaits the auto callback (or runs the code callback with `code`). Convenience for direct use.
    pub async fn finish(self, code: Option<String>) -> FlowResult<OAuthValue> {
        match self.callback {
            OAuthCallback::Auto(future) => future.await,
            OAuthCallback::Code(callback) => callback(code.unwrap_or_default()).await,
        }
    }
}

impl std::fmt::Debug for AuthorizeResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizeResult")
            .field("url", &self.url)
            .field("instructions", &self.instructions)
            .field("mode", &self.mode())
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// `OAuthImplementation.identity`: a sign-in shared with other integrations,
/// stored once under its own integration and listed by each of them.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedIdentity {
    /// Integration holding the shared credentials (`identity:<id>`).
    pub integration_id: String,
    /// Display name shown on the connection (`experimental.identity`).
    pub name: String,
}

/// `OAuthImplementation`: one OAuth method of an integration.
#[async_trait]
pub trait OAuthMethod: Send + Sync + 'static {
    fn integration_id(&self) -> String;
    fn info(&self) -> OAuthMethodInfo;
    /// Starts an authorization. Resources (loopback servers) must stop when `scope` is cancelled.
    async fn authorize(
        &self,
        answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult>;
    /// Whether [`OAuthMethod::refresh`] is implemented.
    fn can_refresh(&self) -> bool {
        false
    }
    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        Ok(value)
    }
    /// Whether [`OAuthMethod::revoke`] is implemented.
    fn can_revoke(&self) -> bool {
        false
    }
    /// Signs the credential out remotely before it is removed; a failure is logged and removal continues.
    async fn revoke(&self, _value: OAuthValue) -> FlowResult<()> {
        Ok(())
    }
    /// Label for a newly connected credential.
    fn label(&self, _value: &OAuthValue) -> Option<String> {
        None
    }
    /// The shared sign-in this method offers, when its credentials live under
    /// another integration (2.5.1 identities).
    fn shared_identity(&self) -> Option<SharedIdentity> {
        None
    }
    /// A problem with a shared sign-in's saved credential, shown on its connection.
    fn shared_status(
        &self,
        _value: &crate::credentials::CredentialValue,
    ) -> Option<super::connections::ConnectionStatus> {
        None
    }
}

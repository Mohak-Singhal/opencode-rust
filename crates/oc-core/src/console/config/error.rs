//! Load errors for the Console configuration and the sign-in messages they carry.

use crate::shared_cache;
use oc_ai::credentials::integration::ConnectionStatus;
use serde_json::{Value, json};

const SIGNED_OUT: &str = "Reconnect OpenCode Console to continue";

fn sso_message(organization: Option<&str>) -> String {
    format!(
        "Sign in with SSO again to use {}",
        organization.unwrap_or("your OpenCode Console organization")
    )
}

/// Why the Console config could not be loaded.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadError {
    /// The Console session or refresh token was revoked or expired; only a new device login recovers.
    SignedOut,
    /// The organization enforces SSO and the user's SSO proof is missing or expired.
    SsoRequired {
        organization: Option<String>,
        url: String,
    },
    Other(String),
    /// A failure worth retrying: the network, a timeout, or HTTP 408, 429, 500, 502, 503 or 504.
    Transient(String),
}

impl LoadError {
    /// The connection status a well-formed Console error reports (`connectionStatus`); anything else may be
    /// transient and changes nothing.
    pub(super) fn status(&self) -> Option<ConnectionStatus> {
        match self {
            LoadError::SignedOut => Some(ConnectionStatus::needs_auth(SIGNED_OUT, None)),
            LoadError::SsoRequired { organization, url } => Some(ConnectionStatus::needs_auth(
                sso_message(organization.as_deref()),
                Some(url.clone()),
            )),
            LoadError::Other(_) | LoadError::Transient(_) => None,
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::SignedOut => write!(f, "{SIGNED_OUT}."),
            LoadError::SsoRequired { organization, .. } => {
                write!(f, "{}.", sso_message(organization.as_deref()))
            }
            LoadError::Other(message) | LoadError::Transient(message) => f.write_str(message),
        }
    }
}

/// A non-2xx answer's error, transient for 408, 429 and the 5xx statuses Effect's `retryTransient` retries.
pub(super) fn status_failure(status: u16, url: &str) -> LoadError {
    let message = format!("StatusCode: non 2xx status code ({status} GET {url})");
    if shared_cache::transient_status(status) {
        LoadError::Transient(message)
    } else {
        LoadError::Other(message)
    }
}

/// Whether a 403 body is Console's SSO error (`SsoRequired`).
pub(super) fn sso_required(body: &str) -> bool {
    serde_json::from_str::<Value>(body).ok().is_some_and(|b| {
        b.get("_tag") == Some(&json!("SsoRequired"))
            && b.get("orgId").is_some_and(Value::is_string)
            && b.get("connectionId").is_some_and(Value::is_string)
    })
}

/// A load error as the shared cache keeps it.
pub(super) fn shared(error: LoadError) -> shared_cache::LoadError {
    let transient = matches!(error, LoadError::Transient(_));
    shared_cache::LoadError::new(error.to_string(), transient)
}

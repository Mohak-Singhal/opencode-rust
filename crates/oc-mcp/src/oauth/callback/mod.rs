//! Interactive OAuth authorization (`authorize`, `core/src/mcp/oauth.ts`) with its loopback callback
//! server on 127.0.0.1.
//!
//! Some authorization servers (Clerk) rewrite a 127.0.0.1 redirect to localhost before sending the browser back,
//! and issue the code for the rewritten URI. Both are registered, and the token exchange repeats the one used.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body as AxumBody;
use axum::extract::State;
use axum::http::{HeaderMap, Response, StatusCode, Uri};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

mod authorize;

use authorize::authorize_inner;
use url::Url;

use super::McpCredentialStore;
use super::page::{self, CallbackPageOptions};
use crate::config::RemoteConfig;
use crate::error::McpError;

/// OAuth attempt lifetime (`integration.ts:261`).
pub const ATTEMPT_LIFETIME: Duration = Duration::from_secs(10 * 60);

pub struct AuthorizeOptions {
    pub name: String,
    pub config: RemoteConfig,
    pub integration_id: String,
    pub method_id: String,
    pub credentials: Option<Arc<dyn McpCredentialStore>>,
}

/// A started authorization: show `instructions` and open `url`; `wait()` resolves with the
/// credential JSON (see [`super::McpCredentialStore`]) once the browser completes the flow.
pub struct AuthorizeHandle {
    pub url: String,
    pub instructions: String,
    /// Always `"auto"`: the callback is received automatically.
    pub mode: &'static str,
    result: oneshot::Receiver<Result<Value, String>>,
    cancel: CancellationToken,
    callback: Arc<CallbackState>,
}

impl AuthorizeHandle {
    /// Waits for the callback and token exchange. Errors carry the failure message
    /// (`Authorization expired` when the attempt outlives its 10 minute lifetime).
    pub async fn wait(self) -> Result<Value, String> {
        let cancel = self.cancel.clone();
        let result = self
            .result
            .await
            .unwrap_or_else(|_| Err("Authorization cancelled".into()));
        cancel.cancel();
        result
    }

    /// Cancels the attempt and closes the callback server.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// The attempt's cancellation token: cancelling it closes the callback server; it is cancelled
    /// once [`AuthorizeHandle::wait`] resolves.
    pub fn canceller(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Hands the attempt a redirect URL pasted from the browser, for when the browser cannot reach this machine.
    pub fn submitter(&self) -> Submitter {
        Submitter(self.callback.clone())
    }
}

/// `submit` of an authorization: a pasted URL is held to the same checks as the browser's redirect, but a wrong
/// paste keeps the login waiting.
#[derive(Clone)]
pub struct Submitter(Arc<CallbackState>);

impl Submitter {
    /// `Err` keeps the attempt waiting; an `error`/`error_description` in the URL ends it with that message.
    pub fn submit(&self, pasted: &str) -> Result<(), String> {
        let state = &self.0;
        let Ok(url) = Url::parse(pasted.trim()) else {
            return Err("Paste the full URL from the browser's address bar".into());
        };
        let param = |key: &str| {
            url.query_pairs()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.into_owned())
        };
        if param("state").as_deref() != Some(state.state.as_str()) {
            return Err("This URL belongs to a different sign-in".into());
        }
        // `error_description ?? error`: an empty description is no error.
        if let Some(error) = param("error_description")
            .or_else(|| param("error"))
            .filter(|e| !e.is_empty())
        {
            if let Some(sender) = state.code.lock().take() {
                let _ = sender.send(Err(error));
            }
            return Ok(());
        }
        let Some(code) = param("code").filter(|c| !c.is_empty()) else {
            return Err("The URL does not contain an authorization code".into());
        };
        tracing::info!(fields = %state.fields, "mcp oauth redirect pasted");
        if let Some(sender) = state.code.lock().take() {
            let _ = sender.send(Ok(CodeMessage {
                code,
                iss: param("iss"),
                host: None,
                respond: None,
            }));
        }
        Ok(())
    }
}

struct CodeMessage {
    code: String,
    iss: Option<String>,
    /// The `Host` the browser's redirect reached; absent for a pasted URL.
    host: Option<String>,
    /// The browser's held callback response; absent for a pasted URL.
    respond: Option<oneshot::Sender<(u16, String)>>,
}

struct CallbackState {
    path: String,
    state: String,
    provider_name: String,
    code: Mutex<Option<oneshot::Sender<Result<CodeMessage, String>>>>,
    fields: String,
}

fn html_response(status: u16, html: String) -> Response<AxumBody> {
    // An out-of-range status (never produced by the exchange leg) degrades to 500 instead of panicking.
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    Response::builder()
        .status(status)
        .header("Content-Type", "text/html")
        .body(AxumBody::from(html))
        .expect("status and static header are valid")
}

async fn handle_callback(
    State(state): State<Arc<CallbackState>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<AxumBody> {
    let base = Url::parse("http://127.0.0.1/").expect("constant base url");
    let url = base.join(&uri.to_string()).unwrap_or(base);
    if url.path() != state.path {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(AxumBody::from("Not found"))
            .expect("status and body are valid");
    }
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let options = CallbackPageOptions::provider(state.provider_name.clone());
    let fail = |reason: String, failure: &str| {
        tracing::warn!(fields = %state.fields, reason = failure, "mcp oauth callback rejected");
        if let Some(sender) = state.code.lock().take() {
            let _ = sender.send(Err(reason.clone()));
        }
        html_response(400, page::error(&reason, &options))
    };
    if let Some(error) = param("error_description")
        .or_else(|| param("error"))
        .filter(|e| !e.is_empty())
    {
        return fail(error, "authorization_error");
    }
    let returned = param("state");
    // Browsers can reach the callback without any OAuth parameters (preflights, prefetches, reloads). Only a
    // redirect from the authorization server may end the login, so keep waiting for it.
    if returned.is_none() && param("code").is_none_or(|c| c.is_empty()) {
        return html_response(400, page::error("Missing authorization code", &options));
    }
    if returned.as_deref() != Some(state.state.as_str()) {
        return fail("OAuth state mismatch".into(), "state_mismatch");
    }
    let Some(code) = param("code").filter(|c| !c.is_empty()) else {
        return fail("Missing authorization code".into(), "missing_code");
    };
    let Some(sender) = state.code.lock().take() else {
        return Response::builder()
            .status(StatusCode::CONFLICT)
            .body(AxumBody::from("OAuth callback already received"))
            .expect("status and body are valid");
    };
    // The page waits for the token exchange so the browser never reports success for a rejected code.
    let (respond, response) = oneshot::channel();
    let host = headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .map(String::from);
    if sender
        .send(Ok(CodeMessage {
            code,
            iss: param("iss"),
            host,
            respond: Some(respond),
        }))
        .is_err()
    {
        return Response::builder()
            .status(StatusCode::CONFLICT)
            .body(AxumBody::from("OAuth callback already received"))
            .expect("status and body are valid");
    }
    match response.await {
        Ok((status, html)) => html_response(status, html),
        Err(_) => Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(AxumBody::empty())
            .expect("status and body are valid"),
    }
}

/// Binds the loopback callback listener: `callback_port`, else the port pinned by
/// `redirect_uri`, else ephemeral.
pub async fn bind_callback(
    config: &RemoteConfig,
) -> Result<(tokio::net::TcpListener, u16, String), McpError> {
    let oauth = config.oauth_config();
    let redirect = oauth
        .and_then(|o| o.redirect_uri.as_deref())
        .and_then(|r| Url::parse(r).ok());
    let path = redirect
        .as_ref()
        .map(|r| r.path().to_string())
        .unwrap_or_else(|| "/callback".to_string());
    let redirect_port = redirect.as_ref().and_then(|r| r.port()).filter(|p| *p != 0);
    let port = oauth
        .and_then(|o| o.callback_port)
        .or(redirect_port)
        .unwrap_or(0);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| McpError::other(e.to_string()))?;
    let port = listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|_| McpError::other("Could not determine MCP OAuth callback port"))?;
    Ok((listener, port, path))
}

/// Starts an interactive authorization for a remote server.
pub async fn authorize(options: AuthorizeOptions) -> Result<AuthorizeHandle, McpError> {
    let attempt = uuid::Uuid::new_v4().to_string();
    let fields = format!(
        "server={} methodID={} oauthAttemptID={}",
        options.name, options.method_id, attempt
    );
    let result = authorize_inner(options.clone_parts(), fields.clone()).await;
    if let Err(error) = &result {
        tracing::warn!(server = %options.name, methodID = %options.method_id, errors = %error, "mcp oauth authorization setup failed");
    }
    result
}

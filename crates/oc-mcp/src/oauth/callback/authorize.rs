//! Authorization flow execution: registration choice, login task and the
//! callback wait/exchange (`oauth.ts` authorize half; extracted from
//! `callback.rs`).

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use parking_lot::Mutex;
use rand::RngCore;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::discovery::{self, DiscoveryState, LATEST_PROTOCOL_VERSION, WwwAuthenticate};
use super::super::fetch::{Body, Fetcher, HttpRequest};
use super::super::page::{self, CallbackPageOptions};
use super::super::{
    AuthOptions, CLIENT_METADATA_URL, Discovery, MemoryStore, Provider, Redirect, TokenStore, auth,
    client_from_credential, configured_discovery, select_resource, to_credential,
};
use super::{ATTEMPT_LIFETIME, AuthorizeHandle, AuthorizeOptions, CallbackState, CodeMessage};
use super::{bind_callback, handle_callback};
use crate::config::RemoteConfig;
use crate::error::McpError;

impl AuthorizeOptions {
    pub(super) fn clone_parts(&self) -> AuthorizeOptions {
        AuthorizeOptions {
            name: self.name.clone(),
            config: self.config.clone(),
            integration_id: self.integration_id.clone(),
            method_id: self.method_id.clone(),
            credentials: self.credentials.clone(),
        }
    }
}

pub(super) async fn authorize_inner(
    input: AuthorizeOptions,
    fields: String,
) -> Result<AuthorizeHandle, McpError> {
    let mut fetch = Fetcher::new(input.name.clone());
    fetch.fields.push(("attempt".into(), fields.clone()));
    tracing::info!(fields = %fields, "mcp oauth authorization started");
    let oauth = input.config.oauth_config().cloned();
    let store = Arc::new(MemoryStore::default());
    preload_client(&input, &store).await?;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let state = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);

    let (listener, port, redirect_path) = bind_callback(&input.config).await?;
    let cancel = CancellationToken::new();
    let (code_tx, code_rx) = oneshot::channel();
    let callback = Arc::new(CallbackState {
        path: redirect_path.clone(),
        state: state.clone(),
        provider_name: input.name.clone(),
        code: Mutex::new(Some(code_tx)),
        fields: fields.clone(),
    });
    let router = axum::Router::new()
        .fallback(handle_callback)
        .with_state(callback.clone());
    let shutdown = cancel.clone();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router)
            .with_graceful_shutdown(async move { shutdown.cancelled().await })
            .await;
    });
    let guard = cancel.clone().drop_guard();

    let server_url = Url::parse(&input.config.url)
        .map_err(|_| McpError::other(format!("Invalid URL: {}", input.config.url)))?;
    // The server's 401 names where its resource metadata lives and which scopes it wants.
    let challenge = probe_challenge(&fetch, &input.config).await;
    let resource_metadata_url = challenge.resource_metadata_url.clone();
    let discovered =
        discover_for_login(&input, &fetch, &server_url, resource_metadata_url.as_ref()).await?;
    let (cimd, registration) = choose_registration(oauth.as_ref(), &discovered);
    tracing::info!(fields = %fields, registration, "mcp oauth client registration selected");

    let authorization_url: Arc<Mutex<Option<Url>>> = Arc::new(Mutex::new(None));
    let captured = authorization_url.clone();
    let open_fields = fields.clone();
    // Where the login found its authorization server and which resource it named, saved with the credential so a
    // refresh need not discover them. A configured metadata URL is read on every refresh instead.
    let saved_discovery = match oauth
        .as_ref()
        .and_then(|o| o.auth_server_metadata_url.as_ref())
    {
        Some(_) => None,
        None => Some((
            discovered.authorization_server_url.clone(),
            select_resource(
                &input.config,
                discovered.resource_metadata.as_ref().map(|r| r.resource()),
            )
            .map(|u| u.to_string()),
        )),
    };
    let loopback = |host: &str| loopback_url(host, port, &redirect_path);
    let configured_redirect = oauth.as_ref().and_then(|o| o.redirect_uri.clone());
    let registered = match &configured_redirect {
        Some(uri) => vec![uri.clone()],
        None => vec![loopback("127.0.0.1"), loopback("localhost")],
    };
    let redirect_url = Arc::new(Mutex::new(
        configured_redirect
            .clone()
            .unwrap_or_else(|| loopback("127.0.0.1")),
    ));
    let provider = Provider::new(
        input.config.clone(),
        store.clone(),
        Some(Redirect {
            url: redirect_url.clone(),
            registered,
            state,
            open: Box::new(move |url| {
                *captured.lock() = Some(url);
                tracing::info!(fields = %open_fields, "mcp oauth awaiting authorization");
            }),
        }),
        cimd.then(|| CLIENT_METADATA_URL.to_string()),
        Some(DiscoveryState {
            resource_metadata_url: resource_metadata_url.as_ref().map(Url::to_string),
            ..discovered
        }),
        fetch.clone(),
    )?;
    let scope = oauth
        .as_ref()
        .and_then(|o| o.scope.clone())
        .or(challenge.scope.clone());
    auth(
        &provider,
        &AuthOptions {
            server_url: Some(server_url.clone()),
            scope: scope.clone(),
            ..Default::default()
        },
        &fetch,
    )
    .await?;
    let Some(url) = authorization_url.lock().clone() else {
        return Err(McpError::other(format!(
            "MCP server \"{}\" did not provide an authorization URL",
            input.name
        )));
    };

    let (result_tx, result_rx) = oneshot::channel();
    tokio::spawn(run_login(LoginTask {
        code_rx,
        deadline: cancel.clone(),
        guard,
        provider,
        store,
        fetch,
        server_url,
        scope,
        configured_redirect,
        redirect_url,
        port,
        redirect_path,
        saved_discovery,
        name: input.name.clone(),
        method_id: input.method_id.clone(),
        config_url: input.config.url.clone(),
        fields,
        result_tx,
    }));

    Ok(AuthorizeHandle {
        url: url.to_string(),
        instructions: format!(
            "Authorize {} in your browser. This window will close automatically.",
            input.name
        ),
        mode: "auto",
        result: result_rx,
        cancel,
        callback,
    })
}

/// Reuses the client registered by an earlier login.
async fn preload_client(
    input: &AuthorizeOptions,
    store: &Arc<MemoryStore>,
) -> Result<(), McpError> {
    if let Some(credentials) = &input.credentials {
        let previous = credentials
            .list(&input.integration_id)
            .await
            .map_err(|e| McpError::other(e.to_string()))?
            .pop();
        if let Some(previous) =
            previous.filter(|p| p.value.get("type").and_then(Value::as_str) == Some("oauth"))
            && let Some(client) = client_from_credential(&previous.value)
        {
            store.save_client_information(client).await?;
        }
    }
    Ok(())
}

/// The configured discovery state, or what discovery finds for the server.
async fn discover_for_login(
    input: &AuthorizeOptions,
    fetch: &Fetcher,
    server_url: &Url,
    resource_metadata_url: Option<&Url>,
) -> Result<DiscoveryState, McpError> {
    Ok(match configured_discovery(&input.config, fetch).await? {
        Some(state) => state,
        None => {
            let info =
                discovery::discover_server_info(fetch, server_url, resource_metadata_url).await?;
            DiscoveryState {
                authorization_server_url: info.authorization_server_url,
                resource_metadata_url: None,
                resource_metadata: info.resource_metadata,
                authorization_server_metadata: info.authorization_server_metadata,
            }
        }
    })
}

/// Whether the login uses a client metadata document, and the registration method to log.
fn choose_registration(
    oauth: Option<&crate::config::OAuthConfig>,
    discovered: &DiscoveryState,
) -> (bool, &'static str) {
    let cimd = oauth.and_then(|o| o.client_id.as_ref()).is_none()
        && oauth.and_then(|o| o.redirect_uri.as_ref()).is_none()
        && discovered
            .authorization_server_metadata
            .as_ref()
            .is_some_and(|m| {
                m.client_id_metadata_document_supported()
                    && m.token_endpoint_auth_methods_supported()
                        .is_some_and(|l| l.iter().any(|x| x == "none"))
            });
    let registration = if oauth.and_then(|o| o.client_id.as_ref()).is_some() {
        "static"
    } else if cimd {
        "cimd"
    } else {
        "dcr"
    };
    (cimd, registration)
}

/// Everything the background task of a login needs once the authorization URL is out.
struct LoginTask {
    code_rx: oneshot::Receiver<Result<CodeMessage, String>>,
    deadline: CancellationToken,
    guard: tokio_util::sync::DropGuard,
    provider: Provider,
    store: Arc<MemoryStore>,
    fetch: Fetcher,
    server_url: Url,
    scope: Option<String>,
    configured_redirect: Option<String>,
    redirect_url: Arc<Mutex<String>>,
    port: u16,
    redirect_path: String,
    saved_discovery: Option<(String, Result<String, McpError>)>,
    name: String,
    method_id: String,
    config_url: String,
    fields: String,
    result_tx: oneshot::Sender<Result<Value, String>>,
}

fn loopback_url(host: &str, port: u16, redirect_path: &str) -> String {
    format!("http://{host}:{port}{redirect_path}")
}

/// Waits for the callback, exchanges the code, answers the browser and reports the outcome.
async fn run_login(task: LoginTask) {
    let LoginTask {
        code_rx,
        deadline,
        guard: task_guard,
        provider,
        store,
        fetch,
        server_url,
        scope,
        configured_redirect,
        redirect_url,
        port,
        redirect_path,
        saved_discovery,
        name,
        method_id,
        config_url,
        fields,
        result_tx,
    } = task;
    let loopback = |host: &str| loopback_url(host, port, &redirect_path);
    let _guard = task_guard;
    let received = tokio::select! {
        r = code_rx => r.unwrap_or_else(|_| Err("Authorization cancelled".to_string())),
        _ = tokio::time::sleep(ATTEMPT_LIFETIME) => Err("Authorization expired".to_string()),
        _ = deadline.cancelled() => Err("Authorization cancelled".to_string()),
    };
    let outcome = match received {
        Err(reason) => Err(reason),
        Ok(message) => {
            if configured_redirect.is_none()
                && message.host.as_deref() == Some(format!("localhost:{port}").as_str())
            {
                *redirect_url.lock() = loopback("localhost");
            }
            let exchange = async {
                auth(
                    &provider,
                    &AuthOptions {
                        server_url: Some(server_url.clone()),
                        authorization_code: Some(message.code.clone()),
                        iss: message.iss.clone(),
                        scope: scope.clone(),
                        ..Default::default()
                    },
                    &fetch,
                )
                .await?;
                let Some(tokens) = store.tokens().await? else {
                    return Err(McpError::other(format!("MCP server \"{name}\" did not return OAuth tokens")));
                };
                let client = store.client_information().await?;
                tracing::info!(fields = %fields, hasRefreshToken = tokens.refresh_token.is_some(), expiresIn = ?tokens.expires_in, "mcp oauth authorization completed");
                let discovery = match saved_discovery {
                    Some((authorization_server, resource)) => Some(Discovery { authorization_server, resource: resource? }),
                    None => None,
                };
                Ok(to_credential(&method_id, &config_url, &tokens, client.as_ref(), discovery.as_ref()))
            }
            .await;
            let options = CallbackPageOptions::provider(name.clone());
            if let Some(respond) = message.respond {
                let _ = match &exchange {
                    Ok(_) => respond.send((200, page::success(&options))),
                    Err(error) => respond.send((400, page::error(&error.to_string(), &options))),
                };
            }
            exchange.map_err(|e| e.to_string())
        }
    };
    if let Err(reason) = &outcome {
        tracing::warn!(fields = %fields, errors = %reason, "mcp oauth authorization failed");
    }
    let _ = result_tx.send(outcome);
    // Let the held browser response flush before the graceful shutdown starts.
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// The 401 challenge probe: POST an `initialize` and read `WWW-Authenticate`; 5 s timeout,
/// failures ignored.
async fn probe_challenge(fetch: &Fetcher, config: &RemoteConfig) -> WwwAuthenticate {
    let Ok(url) = Url::parse(&config.url) else {
        return WwwAuthenticate::default();
    };
    let mut headers: Vec<(String, String)> = config
        .headers
        .iter()
        .flatten()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    headers.retain(|(k, _)| {
        !k.eq_ignore_ascii_case("content-type") && !k.eq_ignore_ascii_case("accept")
    });
    headers.push(("content-type".into(), "application/json".into()));
    headers.push((
        "accept".into(),
        "application/json, text/event-stream".into(),
    ));
    let body = json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": {"protocolVersion": LATEST_PROTOCOL_VERSION, "capabilities": {}, "clientInfo": {"name": "opencode"}}
    });
    let request = HttpRequest {
        method: reqwest::Method::POST,
        url,
        headers,
        body: Some(Body::Json(body.to_string())),
    };
    match tokio::time::timeout(Duration::from_secs(5), fetch.fetch(request)).await {
        Ok(Ok(response)) => discovery::parse_www_authenticate(&response.headers),
        _ => WwwAuthenticate::default(),
    }
}

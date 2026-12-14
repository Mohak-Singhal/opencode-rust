//! The SDK `auth()` orchestrator: scope selection, client metadata resolution, issuer checks and
//! the discovery → registration → authorization/token exchange sequence.

use serde_json::{Map, Value, json};
use url::Url;

use crate::error::McpError;

use super::endpoints::{register_client, start_authorization, token_request};
use super::provider::Provider;
use super::{AuthServerMetadata, DiscoveryState, Fetcher, ResourceMetadata, discovery};

/// Options for [`auth`].
#[derive(Clone, Default)]
pub struct AuthOptions {
    pub server_url: Option<Url>,
    pub authorization_code: Option<String>,
    pub iss: Option<String>,
    pub scope: Option<String>,
    pub resource_metadata_url: Option<Url>,
    pub force_reauthorization: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthResult {
    Authorized,
    Redirect,
}

/// SDK `auth()`: retries once after `invalid_client`/`unauthorized_client` (dropping client and
/// tokens) or `invalid_grant` (dropping tokens).
pub async fn auth(
    provider: &Provider,
    options: &AuthOptions,
    fetch: &Fetcher,
) -> Result<AuthResult, McpError> {
    match auth_internal(provider, options, fetch).await {
        Err(McpError::OAuth { code, .. })
            if code == "invalid_client" || code == "unauthorized_client" =>
        {
            if let Some(r) = provider.store.invalidate("client").await {
                r?;
            }
            if let Some(r) = provider.store.invalidate("tokens").await {
                r?;
            }
            auth_internal(provider, options, fetch).await
        }
        Err(McpError::OAuth { code, .. }) if code == "invalid_grant" => {
            if let Some(r) = provider.store.invalidate("tokens").await {
                r?;
            }
            auth_internal(provider, options, fetch).await
        }
        other => other,
    }
}

pub(super) fn determine_scope(
    requested: Option<&str>,
    resource: Option<&ResourceMetadata>,
    metadata: Option<&AuthServerMetadata>,
    client_metadata: &Map<String, Value>,
) -> Option<String> {
    let mut scope = requested
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            resource
                .and_then(|r| r.scopes_supported())
                .map(|s| s.join(" "))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            client_metadata
                .get("scope")
                .and_then(Value::as_str)
                .map(String::from)
        });
    if let Some(s) = &scope {
        let offline = metadata
            .and_then(|m| m.scopes_supported())
            .is_some_and(|l| l.iter().any(|x| x == "offline_access"));
        let refresh_grant = client_metadata
            .get("grant_types")
            .and_then(Value::as_array)
            .is_some_and(|g| g.iter().any(|v| v == "refresh_token"));
        if !s.is_empty() && offline && !s.split(' ').any(|t| t == "offline_access") && refresh_grant
        {
            scope = Some(format!("{s} offline_access"));
        }
    }
    scope.filter(|s| !s.is_empty())
}

pub(super) fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

fn derive_application_type(redirect_uris: Option<&Value>) -> &'static str {
    for raw in redirect_uris
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(Ok(url)) = raw.as_str().map(Url::parse) else {
            continue;
        };
        if url.scheme() != "http" && url.scheme() != "https" {
            return "native";
        }
        if is_loopback(url.host_str().unwrap_or("")) {
            return "native";
        }
    }
    "web"
}

/// `resolveClientMetadata`.
fn resolve_client_metadata(provider: &Provider) -> Map<String, Value> {
    let mut m = provider.client_metadata();
    if !m.contains_key("application_type") {
        let app = derive_application_type(m.get("redirect_uris"));
        m.insert("application_type".into(), json!(app));
    }
    m
}

fn stamp_issuer(mut info: Map<String, Value>, issuer: &str) -> Map<String, Value> {
    info.insert("issuer".into(), json!(issuer));
    info
}

fn discard_if_issuer_mismatch(
    stored: Option<Map<String, Value>>,
    issuer: &str,
) -> Option<Map<String, Value>> {
    let stored = stored?;
    match stored.get("issuer").and_then(Value::as_str) {
        None => Some(stored),
        Some(s) if discovery::issuers_match(s, issuer) => Some(stored),
        Some(_) => None,
    }
}

pub(super) fn parse_url(value: &str) -> Result<Url, McpError> {
    Url::parse(value).map_err(|_| McpError::Network {
        message: format!("Invalid URL: {value}"),
        code: Some("ERR_INVALID_URL".into()),
    })
}

/// What discovery found for this server, plus the state to persist once the issuer checks pass.
struct Discovered {
    authorization_server_url: String,
    metadata: Option<AuthServerMetadata>,
    resource_metadata: Option<ResourceMetadata>,
    fresh: Option<DiscoveryState>,
}

async fn auth_internal(
    provider: &Provider,
    options: &AuthOptions,
    fetch: &Fetcher,
) -> Result<AuthResult, McpError> {
    let server_url = match &options.server_url {
        Some(u) => u.clone(),
        None => parse_url(&provider.config.url)?,
    };
    let client_metadata = resolve_client_metadata(provider);
    let cached = provider.discovery_state().await?;
    let mut resource_metadata_url = options.resource_metadata_url.clone();
    if resource_metadata_url.is_none() {
        resource_metadata_url = cached
            .as_ref()
            .and_then(|c| c.resource_metadata_url.as_deref())
            .and_then(|u| Url::parse(u).ok());
    }
    let Discovered {
        authorization_server_url,
        metadata,
        resource_metadata,
        fresh,
    } = discover(
        provider,
        fetch,
        &server_url,
        resource_metadata_url.as_ref(),
        cached.as_ref(),
    )
    .await?;
    let issuer = metadata
        .as_ref()
        .map(|m| m.issuer().to_string())
        .unwrap_or_else(|| authorization_server_url.clone());
    if options.authorization_code.is_some() {
        check_callback_issuer(cached.as_ref(), &issuer)?;
    }
    if let Some(state) = fresh {
        provider.save_discovery_state(state).await;
    }
    let resource =
        provider.validate_resource_url(resource_metadata.as_ref().map(|r| r.resource()))?;
    let scope = determine_scope(
        options.scope.as_deref(),
        resource_metadata.as_ref(),
        metadata.as_ref(),
        &provider.client_metadata(),
    );

    let client = resolve_client(
        provider,
        options,
        fetch,
        &ClientLookup {
            authorization_server_url: &authorization_server_url,
            metadata: metadata.as_ref(),
            issuer: &issuer,
            client_metadata: &client_metadata,
            scope: scope.as_deref(),
        },
    )
    .await?;

    let exchange = TokenExchange {
        fetch,
        authorization_server_url: &authorization_server_url,
        metadata: metadata.as_ref(),
        resource: &resource,
        issuer: &issuer,
    };
    if let Some(code) = &options.authorization_code {
        validate_iss(options.iss.as_deref(), metadata.as_ref())?;
        exchange_authorization_code(provider, &exchange, code, &client).await?;
        return Ok(AuthResult::Authorized);
    }

    if try_refresh(provider, options, &exchange, &client).await? {
        return Ok(AuthResult::Authorized);
    }

    let (authorization_url, verifier) = start_authorization(
        &authorization_server_url,
        metadata.as_ref(),
        &client,
        &provider.redirect_url(),
        scope.as_deref(),
        provider.state().as_deref(),
        &resource,
    )?;
    provider.store.save_code_verifier(verifier).await?;
    provider.redirect_to_authorization(authorization_url)?;
    Ok(AuthResult::Redirect)
}

/// Uses the cached discovery state, filling in missing parts, or discovers from scratch.
async fn discover(
    provider: &Provider,
    fetch: &Fetcher,
    server_url: &Url,
    resource_metadata_url: Option<&Url>,
    cached: Option<&DiscoveryState>,
) -> Result<Discovered, McpError> {
    let authorization_server_url: String;
    let metadata: Option<AuthServerMetadata>;
    let resource_metadata: Option<ResourceMetadata>;
    let mut fresh = None;
    match cached.filter(|c| !c.authorization_server_url.is_empty()) {
        Some(state) => {
            authorization_server_url = state.authorization_server_url.clone();
            metadata = match &state.authorization_server_metadata {
                Some(m) => Some(m.clone()),
                None => {
                    discovery::discover_authorization_server(fetch, &authorization_server_url)
                        .await?
                }
            };
            resource_metadata = match &state.resource_metadata {
                Some(r) => Some(r.clone()),
                None => match discovery::discover_protected_resource(
                    fetch,
                    server_url,
                    resource_metadata_url,
                )
                .await
                {
                    Ok(r) => Some(r),
                    Err(e @ McpError::Network { .. }) => return Err(e),
                    Err(_) => None,
                },
            };
            if metadata != state.authorization_server_metadata
                || resource_metadata != state.resource_metadata
            {
                provider
                    .save_discovery_state(DiscoveryState {
                        authorization_server_url: authorization_server_url.clone(),
                        resource_metadata_url: resource_metadata_url.map(Url::to_string),
                        resource_metadata: resource_metadata.clone(),
                        authorization_server_metadata: metadata.clone(),
                    })
                    .await;
            }
        }
        None => {
            let info =
                discovery::discover_server_info(fetch, server_url, resource_metadata_url).await?;
            authorization_server_url = info.authorization_server_url;
            metadata = info.authorization_server_metadata;
            resource_metadata = info.resource_metadata;
            fresh = Some(DiscoveryState {
                authorization_server_url: authorization_server_url.clone(),
                resource_metadata_url: resource_metadata_url.map(Url::to_string),
                resource_metadata: resource_metadata.clone(),
                authorization_server_metadata: metadata.clone(),
            });
        }
    }
    Ok(Discovered {
        authorization_server_url,
        metadata,
        resource_metadata,
        fresh,
    })
}

/// On the callback leg, refuses to send the code to an authorization server other than the one redirected to.
fn check_callback_issuer(cached: Option<&DiscoveryState>, issuer: &str) -> Result<(), McpError> {
    let recorded = cached.map(|c| {
        c.authorization_server_metadata
            .as_ref()
            .map(|m| m.issuer().to_string())
            .unwrap_or_else(|| c.authorization_server_url.clone())
    });
    match recorded {
        None => {
            return Err(McpError::other(format!(
                "Authorization server changed between redirect and callback (redirected to {}, callback resolved {}); refusing to send authorization_code/code_verifier to a different token endpoint",
                serde_json::to_string("discoveryState was not available on the callback leg; ensure your provider persists discoveryState alongside codeVerifier").expect("serializing a string cannot fail"),
                serde_json::to_string(issuer).expect("serializing a string cannot fail")
            )));
        }
        Some(recorded) if !discovery::issuers_match(&recorded, issuer) => {
            return Err(McpError::other(format!(
                "Authorization server changed between redirect and callback (redirected to {}, callback resolved {}); refusing to send authorization_code/code_verifier to a different token endpoint",
                serde_json::to_string(&recorded).expect("serializing a string cannot fail"),
                serde_json::to_string(issuer).expect("serializing a string cannot fail")
            )));
        }
        _ => {}
    }
    Ok(())
}

/// Inputs for finding or registering the OAuth client.
struct ClientLookup<'a> {
    authorization_server_url: &'a str,
    metadata: Option<&'a AuthServerMetadata>,
    issuer: &'a str,
    client_metadata: &'a Map<String, Value>,
    scope: Option<&'a str>,
}

/// The stored client for this issuer, or a new one (client metadata document or dynamic registration).
async fn resolve_client(
    provider: &Provider,
    options: &AuthOptions,
    fetch: &Fetcher,
    lookup: &ClientLookup<'_>,
) -> Result<Map<String, Value>, McpError> {
    let issuer = lookup.issuer;
    let raw_client = provider.client_information().await?;
    let mut client = discard_if_issuer_mismatch(raw_client, issuer);
    if let Some(c) = &client
        && !c.contains_key("issuer")
    {
        let stamped = stamp_issuer(c.clone(), issuer);
        provider
            .store
            .save_client_information(stamped.clone())
            .await?;
        client = Some(stamped);
    }
    let client = match client {
        Some(c) => c,
        None => {
            if options.authorization_code.is_some() {
                return Err(McpError::other(
                    "Existing OAuth client information is required when exchanging an authorization code",
                ));
            }
            let supports_cimd = lookup
                .metadata
                .is_some_and(|m| m.client_id_metadata_document_supported());
            if let Some(url) = &provider.client_metadata_url
                && !is_https_url(url)
            {
                return Err(McpError::OAuth {
                    code: "invalid_client_metadata".into(),
                    message: format!(
                        "clientMetadataUrl must be a valid HTTPS URL with a non-root pathname, got: {url}"
                    ),
                });
            }
            let info = match (&provider.client_metadata_url, supports_cimd) {
                (Some(url), true) => {
                    let mut m = Map::new();
                    m.insert("client_id".into(), json!(url));
                    m.insert("issuer".into(), json!(issuer));
                    m
                }
                _ => {
                    let registered = register_client(
                        fetch,
                        lookup.authorization_server_url,
                        lookup.metadata,
                        lookup.client_metadata,
                        lookup.scope,
                    )
                    .await?;
                    stamp_issuer(registered, issuer)
                }
            };
            provider.store.save_client_information(info.clone()).await?;
            info
        }
    };
    Ok(client)
}

/// What a token request needs besides its grant parameters.
struct TokenExchange<'a> {
    fetch: &'a Fetcher,
    authorization_server_url: &'a str,
    metadata: Option<&'a AuthServerMetadata>,
    resource: &'a Url,
    issuer: &'a str,
}

async fn exchange_authorization_code(
    provider: &Provider,
    exchange: &TokenExchange<'_>,
    code: &str,
    client: &Map<String, Value>,
) -> Result<(), McpError> {
    let verifier = provider.code_verifier().await?;
    let client_info = provider
        .client_information()
        .await?
        .unwrap_or(client.clone());
    let params = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("code".to_string(), code.to_string()),
        ("code_verifier".to_string(), verifier),
        ("redirect_uri".to_string(), provider.redirect_url()),
    ];
    let mut tokens = token_request(
        exchange.fetch,
        exchange.authorization_server_url,
        exchange.metadata,
        params,
        &client_info,
        exchange.resource,
    )
    .await?;
    tokens.issuer = Some(exchange.issuer.to_string());
    provider.store.save_tokens(tokens).await?;
    Ok(())
}

/// Refreshes stored tokens when possible. Returns true when new tokens were saved.
async fn try_refresh(
    provider: &Provider,
    options: &AuthOptions,
    exchange: &TokenExchange<'_>,
    client: &Map<String, Value>,
) -> Result<bool, McpError> {
    let issuer = exchange.issuer;
    let mut tokens = provider.store.tokens().await?;
    if let Some(t) = &tokens {
        match &t.issuer {
            Some(stored) if !discovery::issuers_match(stored, issuer) => tokens = None,
            Some(_) => {}
            None => {
                let mut stamped = t.clone();
                stamped.issuer = Some(issuer.to_string());
                provider.store.save_tokens(stamped.clone()).await?;
                tokens = Some(stamped);
            }
        }
    }
    if let Some(refresh) = tokens.as_ref().and_then(|t| t.refresh_token.clone())
        && !options.force_reauthorization
    {
        let params = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh.clone()),
        ];
        match token_request(
            exchange.fetch,
            exchange.authorization_server_url,
            exchange.metadata,
            params,
            client,
            exchange.resource,
        )
        .await
        {
            Ok(mut new_tokens) => {
                if new_tokens.refresh_token.is_none() {
                    new_tokens.refresh_token = Some(refresh);
                }
                new_tokens.issuer = Some(issuer.to_string());
                provider.store.save_tokens(new_tokens).await?;
                return Ok(true);
            }
            Err(error @ McpError::Other(_))
                if error
                    .to_string()
                    .starts_with("Refusing to send credentials") =>
            {
                return Err(error);
            }
            Err(McpError::OAuth { code, message }) if code != "server_error" => {
                return Err(McpError::OAuth { code, message });
            }
            Err(_) => {}
        }
    }
    Ok(false)
}

fn is_https_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|u| u.scheme() == "https" && u.path() != "/")
}

fn validate_iss(iss: Option<&str>, metadata: Option<&AuthServerMetadata>) -> Result<(), McpError> {
    let Some(metadata) = metadata else {
        return Ok(());
    };
    let expected = metadata.issuer();
    let mismatch = |received: Option<&str>| {
        McpError::other(format!(
            "Issuer mismatch in authorization response (RFC 9207): expected {}, received {}",
            serde_json::to_string(expected).expect("serializing a string cannot fail"),
            received
                .map(|r| serde_json::to_string(r).expect("serializing a string cannot fail"))
                .unwrap_or_else(|| "undefined".into())
        ))
    };
    match iss {
        None if metadata.iss_parameter_supported() => Err(mismatch(None)),
        None => Ok(()),
        Some(iss) if iss != expected => Err(mismatch(Some(iss))),
        Some(_) => Ok(()),
    }
}

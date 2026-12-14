//! Authorization-server requests: PKCE, the authorization URL, token requests and dynamic client
//! registration.

use base64::Engine;
use rand::Rng;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::error::McpError;

use super::flow::{is_loopback, parse_url};
use super::{AuthServerMetadata, Body, Fetcher, HttpRequest, Tokens, fetch};

/// PKCE (`pkce-challenge`): 43-char verifier, S256 challenge.
pub fn pkce() -> (String, String) {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut rng = rand::rng();
    let verifier: String = (0..43)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

fn set_param(pairs: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some(index) = pairs.iter().position(|(k, _)| k == key) {
        pairs[index].1 = value.to_string();
        let mut i = index + 1;
        while i < pairs.len() {
            if pairs[i].0 == key {
                pairs.remove(i);
            } else {
                i += 1;
            }
        }
    } else {
        pairs.push((key.to_string(), value.to_string()));
    }
}

/// `startAuthorization`.
pub fn start_authorization(
    authorization_server_url: &str,
    metadata: Option<&AuthServerMetadata>,
    client: &Map<String, Value>,
    redirect_url: &str,
    scope: Option<&str>,
    state: Option<&str>,
    resource: &Url,
) -> Result<(Url, String), McpError> {
    let mut url = match metadata {
        Some(m) => {
            let url = parse_url(m.authorization_endpoint())?;
            if !m.response_types_supported().iter().any(|r| r == "code") {
                return Err(McpError::other(
                    "Incompatible auth server: does not support response type code",
                ));
            }
            if let Some(methods) = m.code_challenge_methods_supported()
                && !methods.iter().any(|m| m == "S256")
            {
                return Err(McpError::other(
                    "Incompatible auth server: does not support code challenge method S256",
                ));
            }
            url
        }
        None => parse_url(authorization_server_url)?
            .join("/authorize")
            .map_err(|e| McpError::other(e.to_string()))?,
    };
    let (verifier, challenge) = pkce();
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    set_param(&mut pairs, "response_type", "code");
    set_param(
        &mut pairs,
        "client_id",
        client
            .get("client_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    set_param(&mut pairs, "code_challenge", &challenge);
    set_param(&mut pairs, "code_challenge_method", "S256");
    set_param(&mut pairs, "redirect_uri", redirect_url);
    if let Some(state) = state.filter(|s| !s.is_empty()) {
        set_param(&mut pairs, "state", state);
    }
    if let Some(scope) = scope.filter(|s| !s.is_empty()) {
        set_param(&mut pairs, "scope", scope);
    }
    set_param(&mut pairs, "resource", resource.as_str());
    url.set_query(Some(&fetch::encode_form(&pairs)));
    Ok((url, verifier))
}

pub(super) fn select_auth_method(
    client: &Map<String, Value>,
    supported: &[String],
) -> &'static str {
    let has_secret = client.get("client_secret").is_some_and(|v| !v.is_null());
    if let Some(method) = client
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
    {
        for candidate in ["client_secret_basic", "client_secret_post", "none"] {
            if method == candidate
                && (supported.is_empty() || supported.iter().any(|s| s == method))
            {
                return candidate;
            }
        }
    }
    if supported.is_empty() {
        return if has_secret {
            "client_secret_basic"
        } else {
            "none"
        };
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_basic") {
        return "client_secret_basic";
    }
    if has_secret && supported.iter().any(|s| s == "client_secret_post") {
        return "client_secret_post";
    }
    if supported.iter().any(|s| s == "none") {
        return "none";
    }
    if has_secret {
        "client_secret_post"
    } else {
        "none"
    }
}

/// `executeTokenRequest`.
pub(crate) async fn token_request(
    fetch: &Fetcher,
    authorization_server_url: &str,
    metadata: Option<&AuthServerMetadata>,
    mut params: Vec<(String, String)>,
    client: &Map<String, Value>,
    resource: &Url,
) -> Result<Tokens, McpError> {
    let token_url = match metadata {
        Some(m) => parse_url(m.token_endpoint())?,
        None => parse_url(authorization_server_url)?
            .join("/token")
            .map_err(|e| McpError::other(e.to_string()))?,
    };
    if token_url.scheme() != "https" && !is_loopback(token_url.host_str().unwrap_or("")) {
        return Err(McpError::other(format!(
            "Refusing to send credentials to non-https token endpoint '{token_url}'. OAuth token requests MUST use TLS (localhost / 127.0.0.1 / ::1 are exempt)."
        )));
    }
    set_param(&mut params, "resource", resource.as_str());
    let mut request = HttpRequest {
        method: reqwest::Method::POST,
        url: token_url,
        headers: vec![
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
            ("Accept".into(), "application/json".into()),
        ],
        body: None,
    };
    let supported = metadata
        .and_then(|m| m.token_endpoint_auth_methods_supported())
        .unwrap_or_default();
    let client_id = client
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let secret = client
        .get("client_secret")
        .and_then(Value::as_str)
        .map(String::from);
    match select_auth_method(client, &supported) {
        "client_secret_basic" => {
            let Some(secret) = secret else {
                return Err(McpError::other(
                    "client_secret_basic authentication requires a client_secret",
                ));
            };
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{client_id}:{secret}"));
            request = request.header("Authorization", &format!("Basic {encoded}"));
        }
        "client_secret_post" => {
            set_param(&mut params, "client_id", &client_id);
            if let Some(secret) = secret.filter(|s| !s.is_empty()) {
                set_param(&mut params, "client_secret", &secret);
            }
        }
        _ => set_param(&mut params, "client_id", &client_id),
    }
    request.body = Some(Body::Form(params));
    let response = fetch.fetch(request).await?;
    if !response.ok() {
        return Err(fetch::parse_error_response(
            response.status,
            &response.text(),
        ));
    }
    let json = response.json()?;
    match Tokens::parse(&json) {
        Ok(tokens) => Ok(tokens),
        Err(error) => {
            if json.get("error").is_some() {
                Err(fetch::parse_error_response(
                    response.status,
                    &json.to_string(),
                ))
            } else {
                Err(error)
            }
        }
    }
}

/// `registerClient` (RFC 7591 dynamic client registration).
pub(super) async fn register_client(
    fetch: &Fetcher,
    authorization_server_url: &str,
    metadata: Option<&AuthServerMetadata>,
    client_metadata: &Map<String, Value>,
    scope: Option<&str>,
) -> Result<Map<String, Value>, McpError> {
    let url = match metadata {
        Some(m) => match m.registration_endpoint() {
            Some(endpoint) => parse_url(endpoint)?,
            None => {
                return Err(McpError::other(
                    "Incompatible auth server: does not support dynamic client registration",
                ));
            }
        },
        None => parse_url(authorization_server_url)?
            .join("/register")
            .map_err(|e| McpError::other(e.to_string()))?,
    };
    let mut submitted = client_metadata.clone();
    if let Some(scope) = scope {
        submitted.insert("scope".into(), json!(scope));
    }
    let request = HttpRequest {
        method: reqwest::Method::POST,
        url,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: Some(Body::Json(Value::Object(submitted).to_string())),
    };
    let response = fetch.fetch(request).await?;
    if !response.ok() {
        return Err(McpError::other(format!(
            "Dynamic Client Registration rejected (HTTP {}): {}",
            response.status,
            response.text()
        )));
    }
    let json = response.json()?;
    match json {
        Value::Object(obj) if obj.get("client_id").is_some_and(Value::is_string) => Ok(obj),
        _ => Err(McpError::other(
            "Invalid client registration response: client_id is required",
        )),
    }
}

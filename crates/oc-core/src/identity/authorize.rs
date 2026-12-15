//! Interactive OIDC sign-in for an identity (`identity/oidc.ts` authorize,
//! 2.5.1): discovery, authorization code with PKCE over a loopback callback
//! (or a pasted redirect), and the token exchange. Registered on each
//! provider that names the identity, first among its methods; the credential
//! is stored once under `identity:<id>` (see `shared_identity`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use oc_ai::credentials::callback::{Handler, Once, Request, Response};
use oc_ai::credentials::flows::{Received, await_deferred};
use oc_ai::credentials::form::FormAnswer;
use oc_ai::credentials::integration::{
    AuthorizeResult, FlowError, FlowResult, OAuthMethod, OAuthMethodInfo, SharedIdentity,
};
use oc_ai::credentials::page::{self, CallbackPageOptions};
use oc_ai::credentials::pkce;
use oc_ai::credentials::{CredentialValue, OAuthValue};
use oc_config::schema::IdentityInfo;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::oidc::to_credential;
use super::{IdentityService, RefreshFailure, jwt_claims, owns};

const DEFAULT_SCOPE: &str = "openid";

/// The loopback redirect a configured `redirect_uri` must name, validated the
/// way upstream's `loopbackRedirect` does.
fn loopback_redirect(
    name: &str,
    redirect_uri: &str,
    callback_port: Option<u16>,
) -> Result<(String, String, u16), String> {
    // Returns (path, url-without-port-check, port).
    let url = url::Url::parse(redirect_uri).map_err(|_| {
        format!("Invalid redirect_uri for {name}: {redirect_uri} isn't an http:// URL")
    })?;
    if url.scheme() != "http" {
        return Err(format!(
            "Invalid redirect_uri for {name}: {redirect_uri} isn't an http:// URL"
        ));
    }
    if url.host_str() != Some("127.0.0.1") && url.host_str() != Some("localhost") {
        return Err(format!(
            "Invalid redirect_uri for {name}: {redirect_uri} isn't on 127.0.0.1 or localhost"
        ));
    }
    let Some(port) = url.port() else {
        return Err(format!(
            "Invalid redirect_uri for {name}: {redirect_uri} names no port"
        ));
    };
    if let Some(expected) = callback_port
        && expected != port
    {
        return Err(format!(
            "Invalid redirect_uri for {name}: {redirect_uri} doesn't use callback_port {expected}"
        ));
    }
    Ok((url.path().to_string(), redirect_uri.to_string(), port))
}

/// `Identity.signIn`: the OAuth method a provider offers for its identity.
pub struct IdentityOidcMethod {
    /// The provider integration offering this method.
    integration_id: String,
    /// The identity's config ID.
    id: String,
    identity: IdentityInfo,
    service: Arc<IdentityService>,
}

impl IdentityOidcMethod {
    pub fn new(
        integration_id: &str,
        id: &str,
        identity: IdentityInfo,
        service: Arc<IdentityService>,
    ) -> Self {
        Self {
            integration_id: integration_id.into(),
            id: id.into(),
            identity,
            service,
        }
    }

    fn oidc(&self) -> &IdentityInfo {
        &self.identity
    }
}

#[async_trait]
impl OAuthMethod for IdentityOidcMethod {
    fn integration_id(&self) -> String {
        self.integration_id.clone()
    }

    fn info(&self) -> OAuthMethodInfo {
        OAuthMethodInfo::new(
            format!("identity:{}", self.id),
            format!("Sign in with {}", self.identity.name()),
        )
    }

    fn shared_identity(&self) -> Option<SharedIdentity> {
        Some(SharedIdentity {
            integration_id: super::integration_id(&self.id),
            name: self.identity.name().to_string(),
        })
    }

    fn shared_status(
        &self,
        value: &CredentialValue,
    ) -> Option<oc_ai::credentials::integration::ConnectionStatus> {
        if !owns(self.oidc(), value) {
            return Some(
                oc_ai::credentials::integration::ConnectionStatus::needs_auth(
                    "The saved sign-in is for a different identity provider",
                    None,
                ),
            );
        }
        let rejected = matches!(
            value
                .metadata()
                .and_then(|m| m.get("rejected"))
                .and_then(Value::as_bool),
            Some(true)
        );
        if rejected {
            return Some(
                oc_ai::credentials::integration::ConnectionStatus::needs_auth(
                    "The sign-in expired",
                    None,
                ),
            );
        }
        None
    }

    fn label(&self, value: &OAuthValue) -> Option<String> {
        let name = self.identity.name();
        let id_token = value
            .metadata
            .as_ref()
            .and_then(|m| m.get("idToken"))
            .and_then(Value::as_str);
        let who = id_token.and_then(jwt_claims).and_then(|claims| {
            ["email", "preferred_username", "name"]
                .iter()
                .find_map(|k| claims.get(*k).and_then(Value::as_str).map(str::to_string))
        });
        Some(match who {
            Some(who) => format!("{who} · {name}"),
            None => name.to_string(),
        })
    }

    fn can_refresh(&self) -> bool {
        true
    }

    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        self.service
            .refresh_for_method(self.oidc(), &value)
            .await
            .map_err(FlowError::new)
    }

    async fn authorize(
        &self,
        _answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult> {
        let IdentityInfo::Oidc {
            issuer,
            client_id,
            client_secret,
            scope: configured_scope,
            callback_port,
            redirect_uri,
            ..
        } = self.identity.clone()
        else {
            return Err(FlowError::new("identity is not an OIDC sign-in"));
        };
        let name = self.identity.name().to_string();
        let metadata = self
            .service
            .discover_metadata(&self.identity)
            .await
            .map_err(FlowError::new)?;
        let endpoint = |key: &str| {
            metadata
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    FlowError::new(format!(
                        "No OpenID configuration found for {name} at {issuer}"
                    ))
                })
        };
        let authorization_endpoint = endpoint("authorization_endpoint")?;
        let token_endpoint = endpoint("token_endpoint")?;

        let redirect = match &redirect_uri {
            Some(uri) => {
                Some(loopback_redirect(&name, uri, callback_port).map_err(FlowError::new)?)
            }
            None => None,
        };
        let path = redirect
            .as_ref()
            .map(|(p, _, _)| p.clone())
            .unwrap_or_else(|| "/callback".into());
        let bind_port = callback_port
            .or_else(|| redirect.as_ref().map(|(_, _, p)| *p))
            .unwrap_or(0);

        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit_once = once.clone();
        let expected_state = state.clone();
        let path_for_handler = path.clone();
        let provider_name = name.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected_state.clone();
            let path = path_for_handler.clone();
            let provider = provider_name.clone();
            Box::pin(async move {
                let options = CallbackPageOptions::provider(&provider);
                if request.method != "GET" || request.path != path {
                    return Some(Response::new(404, ""));
                }
                // Browsers can reach the callback without OAuth parameters
                // (prefetches, reloads); keep waiting for the redirect.
                if !request.has_param("state")
                    && !request.has_param("code")
                    && !request.has_param("error")
                {
                    return Some(Response::html(
                        400,
                        page::error("Missing authorization code", &options),
                    ));
                }
                // A request without this sign-in's state didn't come from its redirect.
                if request.param("state").as_deref() != Some(state.as_str()) {
                    return Some(Response::html(
                        400,
                        page::error("This link belongs to a different sign-in", &options),
                    ));
                }
                let fail = |once: &Once<FlowResult<Received<String>>>, reason: String| {
                    once.complete(Err(FlowError::new(reason.clone())));
                    Some(Response::html(
                        400,
                        page::error(&reason, &CallbackPageOptions::provider(&provider)),
                    ))
                };
                if let Some(error) = request
                    .param("error_description")
                    .filter(|v| !v.is_empty())
                    .or_else(|| request.param("error").filter(|v| !v.is_empty()))
                {
                    return fail(&once, error);
                }
                let Some(code) = request.param("code").filter(|c| !c.trim().is_empty()) else {
                    return fail(&once, "Missing authorization code".into());
                };
                let (responder, response) = tokio::sync::oneshot::channel();
                if !once.complete(Ok(Received {
                    value: code,
                    responder: Some(responder),
                })) {
                    return Some(Response::new(409, "OAuth callback already received"));
                }
                response.await.ok()
            })
        });
        let bound = oc_ai::credentials::callback::bind("127.0.0.1", bind_port)
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::AddrInUse {
                    FlowError::new(format!(
                        "Port {bind_port} for the {name} sign-in callback is in use"
                    ))
                } else {
                    FlowError::new(error.to_string())
                }
            })?;
        let port = bound.port;
        if let Some((_, _, expected_port)) = &redirect
            && *expected_port != port
        {
            return Err(FlowError::new(format!(
                "The {name} sign-in callback listens on {port}, not {expected_port}"
            )));
        }
        bound.serve(handler, scope.clone());
        let redirect_uri = redirect_uri
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{port}{path}"));

        let scope_str = configured_scope.as_deref().unwrap_or(DEFAULT_SCOPE);
        let mut url = format!(
            "{authorization_endpoint}?{}",
            pkce::form_encode(&[
                ("response_type", "code"),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("scope", scope_str),
                ("state", state.as_str()),
                ("code_challenge", pkce_pair.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
        );
        // Google issues a refresh token only when asked with its own access_type.
        if let Ok(parsed) = url::Url::parse(&url)
            && parsed.host_str() == Some("accounts.google.com")
            && !parsed.query_pairs().any(|(k, _)| k == "access_type")
        {
            url.push_str("&access_type=offline");
        }

        let identity = self.identity.clone();
        let http = oc_util::http::client();
        let client_id = client_id.clone();
        let client_secret = client_secret.clone();
        let redirect_for_exchange = redirect_uri.clone();
        let provider_name = name.clone();
        let callback = async move {
            let received = await_deferred(rx).await?;
            let Received {
                value: code,
                responder,
            } = received;
            let mut form: Vec<(&str, &str)> = vec![
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect_for_exchange.as_str()),
                ("client_id", client_id.as_str()),
                ("code_verifier", pkce_pair.verifier.as_str()),
            ];
            if let Some(secret) = client_secret.as_deref() {
                form.push(("client_secret", secret));
            }
            let exchange = async {
                let response = http
                    .post(&token_endpoint)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .header("Accept", "application/json")
                    .timeout(Duration::from_secs(15))
                    .body(pkce::form_encode(&form))
                    .send()
                    .await
                    .map_err(|e| FlowError::new(e.to_string()))?;
                let status = response.status().as_u16();
                let text = response.text().await.unwrap_or_default();
                if !(200..300).contains(&status) {
                    let parsed: Option<Value> = serde_json::from_str(&text).ok();
                    let reason = parsed
                        .as_ref()
                        .and_then(|p| p.get("error_description"))
                        .and_then(Value::as_str)
                        .or_else(|| {
                            parsed
                                .as_ref()
                                .and_then(|p| p.get("error"))
                                .and_then(Value::as_str)
                        })
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("HTTP {status}"));
                    return Err(FlowError::new(reason));
                }
                let tokens: Value = serde_json::from_str(&text)
                    .map_err(|e| FlowError::new(format!("Invalid token response: {e}")))?;
                to_credential(
                    &identity,
                    &OAuthValue {
                        method_id: super::METHOD.into(),
                        refresh: String::new(),
                        access: String::new(),
                        expires: 0,
                        metadata: None,
                    },
                    &tokens,
                )
                .map_err(|e: RefreshFailure| match e {
                    RefreshFailure::Rejected(reason) | RefreshFailure::Failed(reason) => {
                        FlowError::new(reason)
                    }
                })
            }
            .await;
            let options = CallbackPageOptions::provider(&provider_name);
            let page_response = match &exchange {
                Ok(_) => Response::html(200, page::success(&options)),
                Err(error) => Response::html(400, page::error(&error.message, &options)),
            };
            Received::<()>::respond(responder, page_response);
            exchange
        };
        let submit = oc_ai::credentials::redirect::submit(state, submit_once, |code, _params| {
            Received::pasted(code)
        });
        Ok(AuthorizeResult::auto(
            url,
            format!("Sign in to {name} in your browser. This window will close automatically."),
            callback,
        )
        .with_submit(submit))
    }
}

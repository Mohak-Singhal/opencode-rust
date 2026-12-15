//! LiteLLM browser sign-in (`plugin/provider/litellm.ts`, 2.5.1): sibling
//! of `lite login --pkce` — contract discovery at
//! `/.well-known/litellm-cli-auth`, dynamic client registration, PKCE
//! authorization-code exchange, rotating refresh tokens, revoke on removal.

use super::{Received, await_deferred, bind};
use crate::credentials::callback::{Handler, Once, Request, Response};
use crate::credentials::form::FormAnswer;
use crate::credentials::http::FlowContext;
use crate::credentials::integration::{
    AuthorizeResult, FlowError, FlowResult, OAuthMethod, OAuthMethodInfo,
};
use crate::credentials::page::{self, CallbackPageOptions};
use crate::credentials::pkce;
use crate::credentials::redirect::{self, Params};
use crate::credentials::{Metadata, OAuthValue, now_ms};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const INTEGRATION_ID: &str = "litellm";
pub const METHOD_ID: &str = "browser";
/// Env names carrying the LiteLLM API key (dashboard-named first).
pub const KEY_ENV: &[&str] = &["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"];
/// Env names carrying a preset proxy base URL.
pub const BASE_URL_ENV: &[&str] = &["LITELLM_BASE_URL", "LITELLM_PROXY_URL"];
pub const INSTRUCTIONS: &str = "Sign in to LiteLLM in your browser and approve OpenCode. This window will close automatically.";
const TOO_OLD: &str = "This LiteLLM proxy doesn't offer browser sign-in, which needs LiteLLM v1.99.0 or later. Connect with a LiteLLM API key instead.";
/// Prefix of the renewal-refused message core discovery watches for
/// (upstream's typed `RenewalRefused` has no port equivalent).
pub const RENEWAL_REFUSED_PREFIX: &str = "LiteLLM refused to renew your sign-in";

/// LiteLLM serves its OpenAI routes with and without `/v1`, so both
/// spellings of the URL name the same proxy (`resolveRoot`).
pub fn resolve_root(input: Option<&str>) -> Option<String> {
    let input = input?.trim();
    if input.is_empty() {
        return None;
    }
    let url = url::Url::parse(input).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let joined = format!("{}{}", url.origin().ascii_serialization(), url.path());
    let trimmed = joined.trim_end_matches('/');
    Some(trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_string())
}

/// The preset base URL from the environment (`LITELLM_BASE_URL` first).
pub fn env_root() -> Option<String> {
    BASE_URL_ENV
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .and_then(|value| resolve_root(Some(&value)))
}

/// The shared baseURL form field (oauth and key methods, preset absent).
pub fn base_url_form() -> Vec<Value> {
    vec![json!({
        "type": "string",
        "key": "baseURL",
        "title": "LiteLLM proxy URL",
        "placeholder": "e.g. http://localhost:4000",
        "pattern": "^https?://\\S+$",
        "required": true,
    })]
}

#[derive(Debug, Deserialize)]
struct Contract {
    #[allow(dead_code)]
    contract_version: u64,
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: String,
    revocation_endpoint: String,
    resource: String,
    code_challenge_methods_supported: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Tokens {
    access_token: String,
    expires_in: f64,
    refresh_token: String,
    user_id: Option<String>,
    team_id: Option<String>,
}

/// What renewing and revoking a sign-in need, kept on its credential
/// (`SignIn` metadata).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignIn {
    #[serde(rename = "baseURL")]
    pub base_url: String,
    #[serde(rename = "clientID")]
    pub client_id: String,
    #[serde(rename = "tokenEndpoint")]
    pub token_endpoint: String,
    #[serde(rename = "revocationEndpoint")]
    pub revocation_endpoint: String,
    pub resource: String,
    #[serde(rename = "userID", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(rename = "teamID", skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(rename = "teamName", skip_serializing_if = "Option::is_none")]
    pub team_name: Option<String>,
}

fn decode_sign_in(metadata: Option<&Metadata>) -> Option<SignIn> {
    let value = metadata?;
    serde_json::from_value(Value::Object(value.clone())).ok()
}

/// An OAuth error LiteLLM answered with (`Refusal`).
#[derive(Debug)]
struct Refusal {
    code: Option<String>,
    reason: String,
}

impl Refusal {
    fn message(&self) -> String {
        format!("LiteLLM refused the sign-in: {}", self.reason)
    }
}

enum PostError {
    Refusal(Refusal),
    Flow(FlowError),
}

pub struct LiteLLMBrowser {
    pub ctx: FlowContext,
    /// Preset proxy root from config settings or the environment; when set,
    /// neither method shows the baseURL form.
    pub configured_base_url: Option<String>,
    /// No-redirect client: a 307/308 would replay the code, verifier or
    /// refresh token to wherever it points.
    http: reqwest::Client,
}

impl LiteLLMBrowser {
    pub fn new(ctx: FlowContext, configured_base_url: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| ctx.http.clone());
        Self {
            ctx,
            configured_base_url,
            http,
        }
    }

    fn root(&self, answer: &FormAnswer) -> Option<String> {
        self.configured_base_url
            .clone()
            .filter(|root| !root.is_empty())
            .or_else(|| {
                answer
                    .get("baseURL")
                    .and_then(Value::as_str)
                    .and_then(|v| resolve_root(Some(v)))
            })
            .or_else(env_root)
    }
}

fn options() -> CallbackPageOptions<'static> {
    CallbackPageOptions::provider("LiteLLM")
}

fn callback_error(request: &impl Params, state: &str) -> Option<String> {
    if request.param("state").as_deref() != Some(state) {
        return Some("Invalid OAuth state".into());
    }
    if request.has_param("error") {
        return Some(
            request
                .param("error_description")
                .filter(|v| !v.is_empty())
                .or_else(|| request.param("error").filter(|v| !v.is_empty()))
                .unwrap_or_else(|| "Authorization denied".into()),
        );
    }
    if request.param("code").is_some_and(|c| !c.trim().is_empty()) {
        None
    } else {
        Some("Missing authorization code".into())
    }
}

/// LiteLLM's own client checks the same: the document must be issued for
/// the proxy it was read from, and every endpoint must be on that origin,
/// so a sign-in never sends a code or refresh token anywhere else.
fn validate_contract(contract: &Contract, root: &str) -> Result<(), FlowError> {
    if !contract
        .code_challenge_methods_supported
        .iter()
        .any(|method| method == "S256")
    {
        return Err(FlowError::new(
            "This LiteLLM proxy doesn't support PKCE S256 sign-in",
        ));
    }
    if resolve_root(Some(&contract.issuer)).as_deref() != Some(root) {
        return Err(FlowError::new(format!(
            "This LiteLLM proxy signs in at {}. Set that as its URL, then sign in again.",
            contract.issuer
        )));
    }
    let origin = url::Url::parse(root)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default();
    let foreign: Vec<&str> = [
        contract.authorization_endpoint.as_str(),
        contract.token_endpoint.as_str(),
        contract.registration_endpoint.as_str(),
        contract.revocation_endpoint.as_str(),
        contract.resource.as_str(),
    ]
    .into_iter()
    .filter(|endpoint| {
        url::Url::parse(endpoint)
            .map(|url| url.origin().ascii_serialization() != origin)
            .unwrap_or(true)
    })
    .collect();
    if !foreign.is_empty() {
        return Err(FlowError::new(format!(
            "LiteLLM's sign-in names endpoints outside {origin}: {}",
            foreign.join(", ")
        )));
    }
    Ok(())
}

impl LiteLLMBrowser {
    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .header("Accept", "application/json")
            .header("User-Agent", &self.ctx.user_agent)
    }

    /// POST without following redirects; non-2xx becomes a `Refusal`.
    async fn post(
        &self,
        url: &str,
        body: reqwest::Body,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Response, PostError> {
        let mut builder = self.request(reqwest::Method::POST, url).body(body);
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| PostError::Flow(FlowError::new(e.to_string())))?;
        if (200..300).contains(&response.status().as_u16()) {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let field = |key: &str| {
            parsed
                .as_ref()
                .and_then(|p| p.get(key))
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        Err(PostError::Refusal(Refusal {
            code: field("error"),
            reason: field("error_description")
                .or_else(|| field("detail"))
                .or_else(|| field("error"))
                .unwrap_or_else(|| format!("HTTP {status}")),
        }))
    }

    async fn discover_sign_in(&self, root: &str) -> Result<Contract, FlowError> {
        let contract: Result<Contract, FlowError> = async {
            let response = self
                .request(reqwest::Method::GET, &format!("{root}/.well-known/litellm-cli-auth"))
                .send()
                .await
                .map_err(|error| {
                    if error.is_timeout() || error.is_connect() {
                        FlowError::new(format!(
                            "Couldn't reach the LiteLLM proxy at {root}. Check its URL and try again."
                        ))
                    } else {
                        FlowError::new(TOO_OLD)
                    }
                })?;
            if !response.status().is_success() {
                return Err(FlowError::new(TOO_OLD));
            }
            response
                .json()
                .await
                .map_err(|_| FlowError::new(TOO_OLD))
        }
        .await;
        let contract = contract?;
        validate_contract(&contract, root)?;
        Ok(contract)
    }

    /// Exchanges a code or refresh token. A refresh token works once:
    /// LiteLLM refuses it after it rotates, so the new pair is kept.
    async fn tokens(&self, sign: &SignIn, form: &[(&str, &str)]) -> Result<OAuthValue, PostError> {
        let response = self
            .post(
                &sign.token_endpoint,
                reqwest::Body::from(pkce::form_encode(form)),
                None,
            )
            .await?;
        let tokens: Tokens = response
            .json()
            .await
            .map_err(|_| PostError::Flow(FlowError::new("Invalid LiteLLM token response")))?;
        if tokens.expires_in.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
            || tokens.access_token.is_empty()
        {
            return Err(PostError::Flow(FlowError::new(
                "Invalid LiteLLM token response",
            )));
        }
        let metadata = SignIn {
            base_url: sign.base_url.clone(),
            client_id: sign.client_id.clone(),
            token_endpoint: sign.token_endpoint.clone(),
            revocation_endpoint: sign.revocation_endpoint.clone(),
            resource: sign.resource.clone(),
            user_id: tokens.user_id.clone().filter(|v| !v.is_empty()),
            team_id: tokens.team_id.clone().filter(|v| !v.is_empty()),
            team_name: sign.team_name.clone(),
        };
        let metadata_value = serde_json::to_value(&metadata)
            .ok()
            .and_then(|v| v.as_object().cloned());
        Ok(OAuthValue {
            method_id: METHOD_ID.into(),
            access: tokens.access_token,
            refresh: tokens.refresh_token,
            expires: (now_ms() as f64 + tokens.expires_in * 1000.0).max(0.0) as u64,
            metadata: metadata_value,
        })
    }

    /// The token response names the team only by ID; a member may read
    /// their team's info, which has its name.
    async fn with_team_name(&self, root: &str, credential: OAuthValue) -> OAuthValue {
        let team_id = decode_sign_in(credential.metadata.as_ref())
            .and_then(|sign| sign.team_id.clone())
            .filter(|id| !id.is_empty());
        let Some(team_id) = team_id else {
            return credential;
        };
        let Ok(response) = self
            .request(reqwest::Method::GET, &format!("{root}/team/info"))
            .query(&[("team_id", team_id.as_str())])
            .bearer_auth(&credential.access)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        else {
            return credential;
        };
        if !response.status().is_success() {
            return credential;
        }
        let Ok(body) = response.json::<Value>().await else {
            return credential;
        };
        let alias = body
            .get("team_info")
            .and_then(|info| info.get("team_alias"))
            .and_then(Value::as_str)
            .filter(|alias| !alias.is_empty())
            .map(String::from);
        let mut credential = credential;
        if let (Some(alias), Some(metadata)) = (alias, credential.metadata.as_mut()) {
            metadata.insert("teamName".into(), json!(alias));
        }
        credential
    }
}

#[async_trait]
impl OAuthMethod for LiteLLMBrowser {
    fn integration_id(&self) -> String {
        INTEGRATION_ID.into()
    }

    fn info(&self) -> OAuthMethodInfo {
        let info = OAuthMethodInfo::new(METHOD_ID, "Sign in with LiteLLM");
        if self.configured_base_url.is_some() {
            info
        } else {
            info.with_form(base_url_form())
        }
    }

    async fn authorize(
        &self,
        answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult> {
        let Some(root) = self.root(&answer) else {
            return Err(FlowError::new("Enter your LiteLLM proxy URL"));
        };
        let contract = self.discover_sign_in(&root).await?;
        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit_once = once.clone();
        let expected = state.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected.clone();
            Box::pin(async move {
                if request.method != "GET" || request.path != "/callback" {
                    return Some(Response::new(404, ""));
                }
                if let Some(error) = callback_error(&request, &state) {
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, page::error(&error, &options())));
                }
                let (responder, response) = tokio::sync::oneshot::channel();
                let code = request.param("code").unwrap_or_default();
                if !once.complete(Ok(Received {
                    value: code,
                    responder: Some(responder),
                })) {
                    return Some(Response::new(409, "OAuth callback already received"));
                }
                response.await.ok()
            })
        });
        let bound = bind("127.0.0.1", 0, None).await?;
        let port = bound.port;
        bound.serve(handler, scope);
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let registration = json!({
            "client_name": "opencode",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        });
        let registered: serde_json::Value = match self
            .post(
                &contract.registration_endpoint,
                reqwest::Body::from(serde_json::to_vec(&registration).unwrap_or_default()),
                None,
            )
            .await
        {
            Ok(response) => response
                .json()
                .await
                .map_err(|_| FlowError::new("Invalid LiteLLM registration response"))?,
            Err(PostError::Refusal(refusal)) => return Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => return Err(error),
        };
        let client_id = registered
            .get("client_id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| FlowError::new("Invalid LiteLLM registration response"))?
            .to_string();
        let url = format!(
            "{}?{}",
            contract.authorization_endpoint,
            pkce::form_encode(&[
                ("response_type", "code"),
                ("client_id", client_id.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("state", state.as_str()),
                ("code_challenge", pkce_pair.challenge.as_str()),
                ("code_challenge_method", "S256"),
                ("resource", contract.resource.as_str()),
            ])
        );
        let sign = SignIn {
            base_url: root.clone(),
            client_id: client_id.clone(),
            token_endpoint: contract.token_endpoint.clone(),
            revocation_endpoint: contract.revocation_endpoint.clone(),
            resource: contract.resource.clone(),
            user_id: None,
            team_id: None,
            team_name: None,
        };
        let flow = self.clone_shallow();
        let callback = async move {
            let received = await_deferred(rx).await?;
            let Received {
                value: code,
                responder,
            } = received;
            let form: Vec<(&str, &str)> = vec![
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", client_id.as_str()),
                ("code_verifier", pkce_pair.verifier.as_str()),
                ("resource", sign.resource.as_str()),
            ];
            let result = match flow.tokens(&sign, &form).await {
                Ok(credential) => Ok(flow.with_team_name(&root, credential).await),
                Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
                Err(PostError::Flow(error)) => Err(error),
            };
            let page_response = match &result {
                Ok(_) => Response::html(200, page::success(&options())),
                Err(error) => Response::html(400, page::error(&error.message, &options())),
            };
            Received::<()>::respond(responder, page_response);
            result
        };
        let submit = redirect::submit(state, submit_once, |code, _params| Received::pasted(code));
        Ok(AuthorizeResult::auto(url, INSTRUCTIONS, callback).with_submit(submit))
    }

    fn can_refresh(&self) -> bool {
        true
    }

    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Err(FlowError::new(format!(
                "{RENEWAL_REFUSED_PREFIX} (the sign-in is missing its LiteLLM details). Sign in with LiteLLM again."
            )));
        };
        let form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", value.refresh.as_str()),
            ("client_id", sign.client_id.as_str()),
            ("resource", sign.resource.as_str()),
        ];
        match self.tokens(&sign, &form).await {
            Ok(credential) => Ok(credential),
            Err(PostError::Refusal(refusal))
                if refusal.code.as_deref() == Some("invalid_grant") =>
            {
                Err(FlowError::new(format!(
                    "{RENEWAL_REFUSED_PREFIX} ({}). Sign in with LiteLLM again.",
                    refusal.reason
                )))
            }
            Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => Err(error),
        }
    }

    fn can_revoke(&self) -> bool {
        true
    }

    async fn revoke(&self, value: OAuthValue) -> FlowResult<()> {
        let Some(sign) = decode_sign_in(value.metadata.as_ref()) else {
            return Ok(());
        };
        let form = pkce::form_encode(&[
            ("token", value.refresh.as_str()),
            ("token_type_hint", "refresh_token"),
            ("client_id", sign.client_id.as_str()),
        ]);
        match self
            .post(
                &sign.revocation_endpoint,
                reqwest::Body::from(form),
                Some(Duration::from_secs(5)),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(PostError::Refusal(refusal)) => Err(FlowError::new(refusal.message())),
            Err(PostError::Flow(error)) => Err(error),
        }
    }

    fn label(&self, value: &OAuthValue) -> Option<String> {
        let sign = decode_sign_in(value.metadata.as_ref())?;
        let parts: Vec<String> = [sign.user_id, sign.team_name.or(sign.team_id)]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }
}

impl LiteLLMBrowser {
    fn clone_shallow(&self) -> Self {
        Self {
            ctx: self.ctx.clone(),
            configured_base_url: self.configured_base_url.clone(),
            http: self.http.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_root_table() {
        let cases = [
            (Some("http://localhost:4000"), Some("http://localhost:4000")),
            (
                Some("http://localhost:4000/"),
                Some("http://localhost:4000"),
            ),
            (
                Some("http://localhost:4000/v1"),
                Some("http://localhost:4000"),
            ),
            (
                Some("http://localhost:4000/v1/"),
                Some("http://localhost:4000"),
            ),
            (
                Some("https://proxy.example.com/prefix/v1?x=1"),
                Some("https://proxy.example.com/prefix"),
            ),
            (Some("unix:///tmp/x"), None),
            (Some("localhost:4000"), None),
            (Some(""), None),
            (None, None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                resolve_root(input),
                expected.map(str::to_string),
                "{input:?}"
            );
        }
    }

    fn contract() -> Contract {
        Contract {
            contract_version: 1,
            issuer: "http://localhost:4000".into(),
            authorization_endpoint: "http://localhost:4000/authorize".into(),
            token_endpoint: "http://localhost:4000/token".into(),
            registration_endpoint: "http://localhost:4000/register".into(),
            revocation_endpoint: "http://localhost:4000/revoke".into(),
            resource: "http://localhost:4000".into(),
            code_challenge_methods_supported: vec!["S256".into()],
        }
    }

    #[test]
    fn validate_contract_rules() {
        assert!(validate_contract(&contract(), "http://localhost:4000").is_ok());
        let mut no_s256 = contract();
        no_s256.code_challenge_methods_supported = vec!["plain".into()];
        assert!(validate_contract(&no_s256, "http://localhost:4000").is_err());
        let mut foreign = contract();
        foreign.token_endpoint = "https://evil.example/token".into();
        assert!(validate_contract(&foreign, "http://localhost:4000").is_err());
        let mut other_issuer = contract();
        other_issuer.issuer = "http://localhost:9999".into();
        assert!(validate_contract(&other_issuer, "http://localhost:4000").is_err());
    }

    #[test]
    fn label_joins_user_and_team() {
        let browser = LiteLLMBrowser::new(FlowContext::new("test"), None);
        let mut metadata = Metadata::new();
        metadata.insert("baseURL".into(), json!("http://localhost:4000"));
        metadata.insert("clientID".into(), json!("cid"));
        metadata.insert("tokenEndpoint".into(), json!("http://localhost:4000/token"));
        metadata.insert(
            "revocationEndpoint".into(),
            json!("http://localhost:4000/revoke"),
        );
        metadata.insert("resource".into(), json!("http://localhost:4000"));
        metadata.insert("userID".into(), json!("alice@company.example"));
        metadata.insert("teamName".into(), json!("Payments"));
        let value = OAuthValue {
            method_id: METHOD_ID.into(),
            refresh: String::new(),
            access: String::new(),
            expires: 0,
            metadata: Some(metadata),
        };
        assert_eq!(
            browser.label(&value).as_deref(),
            Some("alice@company.example · Payments")
        );
    }
}

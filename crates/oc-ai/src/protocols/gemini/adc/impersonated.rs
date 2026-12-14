//! The impersonated service-account and external authorized-user clients.

use super::clients::{Cached, Client};
use super::http::{Request, js_string, oauth_error, opt_str, send};
use super::{Ctx, DEFAULT_UNIVERSE, SCOPE, from_json, now_ms};
use base64::Engine;
use serde_json::{Value, json};

/// `Impersonated` (`impersonated_service_account`).
pub struct Impersonated {
    source: Box<Client>,
    target_principal: String,
    delegates: Value,
    lifetime: Value,
    pub(super) universe: String,
    cached: Cached,
}

impl Impersonated {
    pub(super) fn from_json(json: &Value, ctx: &Ctx) -> Result<Impersonated, String> {
        let source_json = json
            .get("source_credentials")
            .filter(|v| truthy(v))
            .ok_or("The incoming JSON object does not contain a source_credentials field")?;
        let url = json
            .get("service_account_impersonation_url")
            .map(js_string)
            .filter(|s| !s.is_empty())
            .ok_or("The incoming JSON object does not contain a service_account_impersonation_url field")?;
        let source = from_json(source_json, ctx)?;
        if url.chars().count() > 256 {
            return Err(format!("Target principal is too long: {url}"));
        }
        let target = regex::Regex::new(r"([^/]+):(generateAccessToken|generateIdToken)$")
            .expect("constant regex pattern is valid")
            .captures(&url)
            .map(|c| c[1].to_string())
            .ok_or_else(|| format!("Cannot extract target principal from {url}"))?;
        let explicit = opt_str(json, "universe_domain");
        let universe = match explicit {
            None => source.universe_domain(),
            Some(u) if u != source.universe_domain() => {
                return Err(format!(
                    "Universe domain {} in source credentials does not match {u} universe domain set for impersonated credentials.",
                    source.universe_domain()
                ));
            }
            Some(u) => u,
        };
        Ok(Impersonated {
            source: Box::new(source),
            target_principal: target,
            delegates: json
                .get("delegates")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!([])),
            lifetime: json
                .get("lifetime")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!(3600)),
            universe,
            cached: Cached {
                access_token: None,
                expiry_date: Some(1.0),
            },
        })
    }

    pub(super) async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(token) = self
            .cached
            .access_token
            .clone()
            .filter(|_| !self.cached.expiring())
        {
            return Ok(token);
        }
        let source_token = self
            .source
            .access_token(ctx)
            .await
            .map_err(|e| format!("unable to impersonate: Error: {e}"))?;
        let endpoint = ctx
            .endpoints
            .iam_credentials
            .clone()
            .unwrap_or_else(|| format!("https://iamcredentials.{}", self.universe));
        let url = format!(
            "{endpoint}/v1/projects/-/serviceAccounts/{}:generateAccessToken",
            self.target_principal
        );
        let lifetime = format!("{}s", js_string(&self.lifetime));
        let mut request = Request::new(reqwest::Method::POST, url)
            .retry()
            .json(json!({"delegates": self.delegates, "scope": [SCOPE], "lifetime": lifetime}))
            .header("authorization", format!("Bearer {source_token}"));
        if let Some(project) = self.source.quota_project() {
            request = request.header("x-goog-user-project", project);
        }
        let response = send(&ctx.http, &request)
            .await
            .map_err(|e| format!("unable to impersonate: {e}"))?;
        let token = response.data.get("accessToken").map(js_string);
        let expiry = response
            .data
            .get("expireTime")
            .and_then(Value::as_str)
            .and_then(crate::js_date::parse)
            .unwrap_or(f64::NAN);
        self.cached = Cached {
            access_token: token.clone(),
            expiry_date: Some(expiry),
        };
        token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "Could not refresh access token.".to_string())
    }
}

/// `ExternalAccountAuthorizedUserClient` (`external_account_authorized_user`).
pub struct ExternalAuthorizedUser {
    token_url: String,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Value,
    pub(super) quota_project: Option<String>,
    pub(super) universe: String,
    cached: Option<Cached>,
}

impl ExternalAuthorizedUser {
    pub(super) fn from_json(json: &Value) -> ExternalAuthorizedUser {
        let universe = json
            .get("universe_domain")
            .map(js_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_UNIVERSE.into());
        ExternalAuthorizedUser {
            token_url: json
                .get("token_url")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_else(|| format!("https://sts.{universe}/v1/oauthtoken")),
            client_id: json
                .get("client_id")
                .filter(|v| !v.is_null())
                .map(js_string),
            client_secret: json
                .get("client_secret")
                .filter(|v| !v.is_null())
                .map(js_string),
            refresh_token: json.get("refresh_token").cloned().unwrap_or(Value::Null),
            quota_project: json
                .get("quota_project_id")
                .filter(|v| !v.is_null())
                .map(js_string),
            universe,
            cached: None,
        }
    }

    pub(super) async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(cached) = &self.cached
            && !cached.expiring()
        {
            return cached
                .access_token
                .clone()
                .ok_or_else(|| "empty token".to_string());
        }
        let refresh = match &self.refresh_token {
            Value::Null => "undefined".to_string(),
            other => js_string(other),
        };
        let basic = format!(
            "{}:{}",
            self.client_id.clone().unwrap_or_else(|| "undefined".into()),
            self.client_secret
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
        );
        let request = Request::new(reqwest::Method::POST, self.token_url.clone())
            .retry()
            .form(vec![
                ("grant_type".into(), "refresh_token".into()),
                ("refresh_token".into(), refresh),
            ])
            .header(
                "authorization",
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(basic)
                ),
            );
        let response = send(&ctx.http, &request).await.map_err(oauth_error)?;
        let expires_in = response
            .data
            .get("expires_in")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN);
        let cached = Cached {
            access_token: response.data.get("access_token").map(js_string),
            expiry_date: Some(now_ms() + expires_in * 1000.0),
        };
        if let Some(refresh) = response.data.get("refresh_token") {
            self.refresh_token = refresh.clone();
        }
        let token = cached.access_token.clone();
        self.cached = Some(cached);
        token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "Google ADC returned an empty access token".to_string())
    }
}

pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

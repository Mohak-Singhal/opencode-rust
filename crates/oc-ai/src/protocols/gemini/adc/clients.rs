//! The token cache, the [`Client`] enum, and the authorized-user and service-account clients.

use super::compute::Compute;
use super::http::{Request, js_string, send};
use super::impersonated::{ExternalAuthorizedUser, Impersonated};
use super::{Ctx, DEFAULT_UNIVERSE, EAGER_REFRESH_MS, OAUTH2_TOKEN_URL, SCOPE, external, now_ms};
use base64::Engine;
use serde_json::{Value, json};

/// `credentials` of an `OAuth2Client`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cached {
    pub access_token: Option<String>,
    pub expiry_date: Option<f64>,
}

impl Cached {
    /// `isTokenExpiring` (expiry within the eager threshold).
    pub(super) fn expiring(&self) -> bool {
        self.expiry_date
            .is_some_and(|e| e != 0.0 && !e.is_nan() && e <= now_ms() + EAGER_REFRESH_MS)
    }
    pub(super) fn usable(&self) -> Option<String> {
        self.access_token.clone().filter(|_| !self.expiring())
    }
}

/// An ADC client.
pub enum Client {
    User(UserRefresh),
    ServiceAccount(ServiceAccount),
    Compute(Compute),
    Impersonated(Box<Impersonated>),
    External(Box<external::External>),
    ExternalAuthorizedUser(ExternalAuthorizedUser),
}

impl Client {
    /// `getAccessToken().token`.
    pub fn access_token<'a>(
        &'a mut self,
        ctx: &'a Ctx,
    ) -> futures::future::BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            match self {
                Client::User(c) => c.access_token(ctx).await,
                Client::ServiceAccount(c) => c.access_token(ctx).await,
                Client::Compute(c) => c.access_token(ctx).await,
                Client::Impersonated(c) => c.access_token(ctx).await,
                Client::External(c) => c.access_token(ctx).await,
                Client::ExternalAuthorizedUser(c) => c.access_token(ctx).await,
            }
        })
    }

    /// `quotaProjectId` (sent as `x-goog-user-project` on requests made with this client).
    pub(super) fn quota_project(&self) -> Option<String> {
        match self {
            Client::User(c) => c.quota_project.clone(),
            Client::ServiceAccount(c) => c.quota_project.clone(),
            Client::ExternalAuthorizedUser(c) => c.quota_project.clone(),
            Client::External(c) => c.quota_project(),
            _ => None,
        }
    }

    pub(super) fn universe_domain(&self) -> String {
        match self {
            Client::User(c) => c.universe.clone(),
            Client::ServiceAccount(c) => c.universe.clone(),
            Client::Impersonated(c) => c.universe.clone(),
            Client::External(c) => c.universe(),
            Client::ExternalAuthorizedUser(c) => c.universe.clone(),
            Client::Compute(_) => DEFAULT_UNIVERSE.into(),
        }
    }
}

/// `UserRefreshClient` (`authorized_user`).
pub struct UserRefresh {
    client_id: String,
    client_secret: String,
    refresh_token: String,
    quota_project: Option<String>,
    universe: String,
    cached: Cached,
}

impl UserRefresh {
    pub(super) fn from_json(json: &Value) -> Result<UserRefresh, String> {
        let field = |k: &str| json.get(k).map(js_string).filter(|s| !s.is_empty());
        let client_id = field("client_id")
            .ok_or("The incoming JSON object does not contain a client_id field")?;
        let client_secret = field("client_secret")
            .ok_or("The incoming JSON object does not contain a client_secret field")?;
        let refresh_token = field("refresh_token")
            .ok_or("The incoming JSON object does not contain a refresh_token field")?;
        Ok(UserRefresh {
            client_id,
            client_secret,
            refresh_token,
            quota_project: field("quota_project_id"),
            universe: field("universe_domain").unwrap_or_else(|| DEFAULT_UNIVERSE.into()),
            cached: Cached::default(),
        })
    }

    pub(super) async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(token) = self.cached.usable() {
            return Ok(token);
        }
        let request = Request::new(reqwest::Method::POST, ctx.endpoints.oauth2_token())
            .retry()
            .form(vec![
                ("refresh_token".into(), self.refresh_token.clone()),
                ("client_id".into(), self.client_id.clone()),
                ("client_secret".into(), self.client_secret.clone()),
                ("grant_type".into(), "refresh_token".into()),
            ]);
        let response = send(&ctx.http, &request).await.map_err(|e| e.message)?;
        self.cached = tokens(&response.data);
        self.cached
            .access_token
            .clone()
            .ok_or_else(|| "Could not refresh access token.".to_string())
    }
}

/// The `tokens` of a token response (`expires_in` → `expiry_date`).
pub(super) fn tokens(data: &Value) -> Cached {
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_f64)
        .filter(|e| *e != 0.0);
    Cached {
        access_token: data
            .get("access_token")
            .map(js_string)
            .filter(|t| !t.is_empty()),
        expiry_date: expires_in.map(|e| now_ms() + e * 1000.0),
    }
}

/// `JWT` (`service_account`), whose `getAccessToken` goes through gtoken: an RS256 assertion
/// posted to `https://oauth2.googleapis.com/token` (the file's `token_uri` is not used).
pub struct ServiceAccount {
    email: String,
    key: String,
    quota_project: Option<String>,
    universe: String,
    cached: Cached,
}

impl ServiceAccount {
    pub(super) fn from_json(json: &Value) -> Result<ServiceAccount, String> {
        let field = |k: &str| json.get(k).map(js_string).filter(|s| !s.is_empty());
        let email = field("client_email")
            .ok_or("The incoming JSON object does not contain a client_email field")?;
        let key = field("private_key")
            .ok_or("The incoming JSON object does not contain a private_key field")?;
        Ok(ServiceAccount {
            email,
            key,
            quota_project: field("quota_project_id"),
            universe: field("universe_domain").unwrap_or_else(|| DEFAULT_UNIVERSE.into()),
            cached: Cached::default(),
        })
    }

    pub(super) async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(token) = self.cached.usable() {
            return Ok(token);
        }
        let now = chrono::Utc::now().timestamp() as u64;
        let assertion = service_account_assertion(&self.email, &self.key, OAUTH2_TOKEN_URL, now)?;
        let request = Request::new(reqwest::Method::POST, ctx.endpoints.oauth2_token()).form(vec![
            (
                "grant_type".into(),
                "urn:ietf:params:oauth:grant-type:jwt-bearer".into(),
            ),
            ("assertion".into(), assertion),
        ]);
        let response = send(&ctx.http, &request).await.map_err(|e| e.message)?;
        self.cached = tokens(&response.data);
        self.cached
            .access_token
            .clone()
            .ok_or_else(|| "Could not refresh access token.".to_string())
    }
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// gtoken's signed assertion: header `{"alg":"RS256"}`, claims `iss`, `scope`, `aud`, `exp`, `iat`.
pub fn service_account_assertion(
    client_email: &str,
    private_key_pem: &str,
    audience: &str,
    now: u64,
) -> Result<String, String> {
    use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    let header = b64url(br#"{"alg":"RS256"}"#);
    let claims = json!({"iss": client_email, "scope": SCOPE, "aud": audience, "exp": now + 3600, "iat": now});
    let payload = b64url(claims.to_string().as_bytes());
    let input = format!("{header}.{payload}");
    let der = pem_to_der(private_key_pem)?;
    let key = RsaKeyPair::from_pkcs8(&der)
        .or_else(|_| RsaKeyPair::from_der(&der))
        .map_err(|_| "invalid RSA private key".to_string())?;
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| "RSA signing failed".to_string())?;
    Ok(format!("{input}.{}", b64url(&signature)))
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<String>()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .map_err(|e| format!("invalid PEM: {e}"))
}

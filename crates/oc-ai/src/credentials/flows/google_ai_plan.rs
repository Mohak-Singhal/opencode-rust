//! Google AI plan sign-in (`plugin/provider/google-ai-plan.ts` +
//! `oauth/dpop.ts`, 2.5.1): authorization code with PKCE against Google,
//! token exchange and refresh bound to a P-256 DPoP device key (RFC 9449)
//! stored in the credential metadata. The catalog transform and the
//! session http/retry hooks live elsewhere (deferred).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{Received, await_deferred, bind};
use crate::credentials::KvStore;
use crate::credentials::callback::{Handler, Once, Request, Response};
use crate::credentials::form::FormAnswer;
use crate::credentials::http::FlowContext;
use crate::credentials::integration::{
    AuthorizeResult, FlowError, FlowResult, OAuthMethod, OAuthMethodInfo,
};
use crate::credentials::page::{self, CallbackPageOptions};
use crate::credentials::pkce;
use crate::credentials::{OAuthValue, now_ms};

pub const INTEGRATION_ID: &str = "google-ai-plan";
pub const METHOD_ID: &str = "google";
const PLAN_NAME: &str = "Google AI Ultra plan";
const LABEL: &str = "Sign in with Google (AI Ultra)";
const CLIENT_ID: &str = "REDACTED_GOOGLE_OAUTH_0";
const CLIENT_SECRET: &str = "REDACTED_GOOGLE_OAUTH_1";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const QUOTA_SCOPE: &str = "https://www.googleapis.com/auth/generative-language.peruserquota";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const RECONSENT_KEY: &str = "google-ai-plan-reconsent";
const CALLBACK_PATH: &str = "/oauth2callback";

/// A private P-256 device key as a JWK, stored with the credential it signs for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DpopKey {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    pub d: String,
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn b64_decode(text: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .ok()
        .or_else(|| base64::engine::general_purpose::URL_SAFE.decode(text).ok())
}

fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *input.first()?;
    let first = *input.get(1)? as usize;
    let (len, rest) = if first < 0x80 {
        (first, &input[2..])
    } else {
        let n = first & 0x7f;
        let bytes = input.get(2..2 + n)?;
        (
            bytes.iter().fold(0usize, |acc, &b| (acc << 8) | b as usize),
            &input[2 + n..],
        )
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// Creates a new device key from a ring PKCS#8 P-256 pair.
fn generate_key() -> Result<DpopKey, String> {
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|e| e.to_string())?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
        .map_err(|e| e.to_string())?;
    let point = pair.public_key().as_ref();
    if point.len() != 65 {
        return Err("Invalid EC public key".into());
    }
    // PKCS#8 ::= SEQ { version, algId, OCTET STRING(ECPrivateKey) }; the inner
    // SEC1 key is SEQ { version, OCTET STRING(private), [0] params, [1] public }.
    let invalid = || "Invalid generated EC key".to_string();
    let (_, outer, _) = element(pkcs8.as_ref()).ok_or_else(invalid)?;
    let (_, _version, rest) = element(outer).ok_or_else(invalid)?;
    let (_, _alg, rest) = element(rest).ok_or_else(invalid)?;
    let (_, inner, _) = element(rest).ok_or_else(invalid)?;
    let (_, seq, _) = element(inner).ok_or_else(invalid)?;
    let (_, _v2, rest) = element(seq).ok_or_else(invalid)?;
    let (_, private, _) = element(rest).ok_or_else(invalid)?;
    if private.len() != 32 {
        return Err(invalid());
    }
    Ok(DpopKey {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: b64(&point[1..33]),
        y: b64(&point[33..65]),
        d: b64(private),
    })
}

/// Signs a DPoP proof for a POST to `url` (RFC 9449, ES256 raw R||S).
fn proof(
    key: &DpopKey,
    url: &str,
    jti: &str,
    iat: i64,
    nonce: Option<&str>,
) -> Result<String, String> {
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let mut public = vec![0x04u8];
    public.extend(b64_decode(&key.x).ok_or("invalid DPoP key")?);
    public.extend(b64_decode(&key.y).ok_or("invalid DPoP key")?);
    let private = b64_decode(&key.d).ok_or("invalid DPoP key")?;
    let rng = ring::rand::SystemRandom::new();
    let pair = EcdsaKeyPair::from_private_key_and_public_key(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        &private,
        &public,
        &rng,
    )
    .map_err(|e| e.to_string())?;
    let header = json!({
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": {"kty": key.kty, "crv": key.crv, "x": key.x, "y": key.y},
    });
    let mut claims = json!({
        "jti": jti,
        "htm": "POST",
        "htu": format!("{}{}", parsed.origin().ascii_serialization(), parsed.path()),
        "iat": iat,
    });
    if let Some(nonce) = nonce {
        claims["nonce"] = json!(nonce);
    }
    let signing = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let signature = pair
        .sign(&rng, signing.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(format!("{signing}.{}", b64(signature.as_ref())))
}

#[derive(Debug, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: f64,
    id_token: Option<String>,
    scope: Option<String>,
}

struct TokenOutcome {
    status: u16,
    tokens: Option<Tokens>,
    error: Option<String>,
    nonce: Option<String>,
    server_time: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    exp: f64,
    sub: String,
    nonce: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Metadata {
    email: Option<String>,
    sub: String,
    #[serde(rename = "dpopKey")]
    dpop_key: DpopKey,
    #[serde(rename = "dpopNonce", default)]
    dpop_nonce: Option<String>,
}

pub struct GoogleAIPlan {
    ctx: FlowContext,
    storage: Option<Arc<dyn KvStore>>,
}

impl GoogleAIPlan {
    pub fn new(ctx: FlowContext, storage: Option<Arc<dyn KvStore>>) -> Self {
        Self { ctx, storage }
    }

    async fn post(
        &self,
        form: &[(&str, &str)],
        key: &DpopKey,
        jti: &str,
        nonce: Option<&str>,
        iat: Option<i64>,
    ) -> Result<TokenOutcome, FlowError> {
        let iat = iat.unwrap_or_else(|| (now_ms() / 1000) as i64);
        let proof = proof(key, TOKEN_URL, jti, iat, nonce).map_err(FlowError::new)?;
        let mut pairs: Vec<(&str, &str)> = form.to_vec();
        pairs.push(("client_id", CLIENT_ID));
        pairs.push(("client_secret", CLIENT_SECRET));
        let response = self
            .ctx
            .http
            .post(TOKEN_URL)
            .header("DPoP", proof)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .timeout(Duration::from_secs(15))
            .body(pkce::form_encode(&pairs))
            .send()
            .await
            .map_err(|_| {
                FlowError::new("Couldn't reach Google. Check your connection and try again.")
            })?;
        let status = response.status().as_u16();
        let nonce_header = response
            .headers()
            .get("dpop-nonce")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let server_time = response
            .headers()
            .get("date")
            .and_then(|v| v.to_str().ok())
            .and_then(|text| chrono::DateTime::parse_from_rfc2822(text).ok())
            .map(|d| d.timestamp());
        let text = response.text().await.unwrap_or_default();
        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let error = parsed
            .as_ref()
            .and_then(|p| p.get("error"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let tokens = if status == 200 {
            parsed.and_then(|p| serde_json::from_value::<Tokens>(p).ok())
        } else {
            None
        };
        Ok(TokenOutcome {
            status,
            tokens,
            error,
            nonce: nonce_header,
            server_time,
        })
    }

    async fn refresh_inner(&self, value: &OAuthValue) -> FlowResult<OAuthValue> {
        let metadata: Metadata = value
            .metadata
            .as_ref()
            .and_then(|m| serde_json::from_value::<Metadata>(Value::Object(m.clone())).ok())
            .ok_or_else(|| {
                FlowError::new(format!("Sign in again to keep using your {PLAN_NAME}."))
            })?;
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", value.refresh.as_str()),
        ];
        let mut nonce = metadata.dpop_nonce.clone();
        let mut iat: Option<i64> = None;
        let mut result = self
            .post(
                &form,
                &metadata.dpop_key,
                &pkce::random_state(),
                nonce.as_deref(),
                iat,
            )
            .await?;
        // Two rejections are fixed by retrying once each, in either order.
        for _ in 0..2 {
            if result.error.as_deref() == Some("use_dpop_nonce")
                && result.nonce.is_some()
                && nonce != result.nonce
            {
                nonce = result.nonce.clone();
            } else if result.error.as_deref() == Some("invalid_dpop_proof")
                && iat.is_none()
                && result.server_time.is_some()
            {
                iat = result.server_time;
            } else {
                break;
            }
            result = self
                .post(
                    &form,
                    &metadata.dpop_key,
                    &pkce::random_state(),
                    nonce.as_deref(),
                    iat,
                )
                .await?;
        }
        if matches!(
            result.error.as_deref(),
            Some("invalid_grant" | "unauthorized_client")
        ) {
            return Err(FlowError::new(format!(
                "Your {PLAN_NAME} sign-in expired. Run /connect to sign in with Google again."
            )));
        }
        let Some(tokens) = result.tokens else {
            return Err(FlowError::new(format!(
                "Google sign-in failed: {}",
                result
                    .error
                    .unwrap_or_else(|| format!("HTTP {}", result.status))
            )));
        };
        let mut meta = Map::new();
        meta.insert("sub".into(), json!(metadata.sub));
        if let Some(email) = &metadata.email {
            meta.insert("email".into(), json!(email));
        }
        meta.insert(
            "dpopKey".into(),
            serde_json::to_value(&metadata.dpop_key).unwrap_or(Value::Null),
        );
        if let Some(nonce) = result.nonce.clone().or(nonce) {
            meta.insert("dpopNonce".into(), json!(nonce));
        }
        Ok(OAuthValue {
            method_id: METHOD_ID.into(),
            access: tokens.access_token,
            refresh: tokens
                .refresh_token
                .unwrap_or_else(|| value.refresh.clone()),
            expires: now_ms() + (tokens.expires_in * 1000.0) as u64,
            metadata: Some(meta),
        })
    }

    async fn sign_in(
        &self,
        code: &str,
        redirect: &str,
        verifier: &str,
        nonce: &str,
        key: DpopKey,
    ) -> FlowResult<OAuthValue> {
        let jti = b64(&Sha256::digest(code.as_bytes()));
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", redirect),
        ];
        let result = self.post(&form, &key, &jti, None, None).await?;
        let Some(tokens) = result.tokens else {
            return Err(FlowError::new(format!(
                "Google sign-in failed: {}",
                result
                    .error
                    .unwrap_or_else(|| format!("HTTP {}", result.status))
            )));
        };
        if tokens.refresh_token.is_none() {
            if let Some(storage) = &self.storage {
                let _ = storage.set(RECONSENT_KEY, Value::Bool(true)).await;
            }
            return Err(FlowError::new(
                "Google didn't return a refresh token. Sign in again to approve access.",
            ));
        }
        let Some(id_token) = tokens.id_token.as_deref() else {
            return Err(FlowError::new(
                "Google didn't return the expected tokens. Sign in again.",
            ));
        };
        if !tokens
            .scope
            .as_deref()
            .unwrap_or_default()
            .split(' ')
            .any(|scope| scope == QUOTA_SCOPE)
        {
            return Err(FlowError::new(
                "Google didn't grant access to your plan. Sign in again and approve access.",
            ));
        }
        let claims: Option<Claims> = id_token
            .split('.')
            .nth(1)
            .and_then(b64_decode)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let now = now_ms();
        let valid = claims.as_ref().is_some_and(|claims| {
            ["https://accounts.google.com", "accounts.google.com"].contains(&claims.iss.as_str())
                && claims.aud == CLIENT_ID
                && claims.nonce.as_deref() == Some(nonce)
                && claims.exp * 1000.0 >= (now - 60_000) as f64
        });
        let Some(claims) = claims.filter(|_| valid) else {
            return Err(FlowError::new(
                "Google returned an unexpected identity. Sign in again.",
            ));
        };
        let mut meta = Map::new();
        meta.insert("sub".into(), json!(claims.sub));
        if let Some(email) = &claims.email {
            meta.insert("email".into(), json!(email));
        }
        meta.insert(
            "dpopKey".into(),
            serde_json::to_value(&key).unwrap_or(Value::Null),
        );
        let credential = OAuthValue {
            method_id: METHOD_ID.into(),
            access: tokens.access_token,
            refresh: tokens.refresh_token.unwrap_or_default(),
            expires: now + (tokens.expires_in * 1000.0) as u64,
            metadata: Some(meta),
        };
        // Refresh once right away, so a bad key or proof fails here instead of an hour later.
        let refreshed = self.refresh_inner(&credential).await?;
        if let Some(storage) = &self.storage {
            let _ = storage.set(RECONSENT_KEY, Value::Bool(false)).await;
        }
        Ok(refreshed)
    }
}

fn callback_error(request: &Request) -> Option<String> {
    match request.param("error").as_deref() {
        Some("access_denied") => Some("Google sign-in was cancelled.".into()),
        Some(_) => Some("Google sign-in didn't finish. Try again.".into()),
        None if request.param("code").is_some_and(|c| !c.trim().is_empty()) => None,
        None => Some("Missing authorization code".into()),
    }
}

#[async_trait]
impl OAuthMethod for GoogleAIPlan {
    fn integration_id(&self) -> String {
        INTEGRATION_ID.into()
    }

    fn info(&self) -> OAuthMethodInfo {
        OAuthMethodInfo::new(METHOD_ID, LABEL)
    }

    fn can_refresh(&self) -> bool {
        true
    }

    fn can_revoke(&self) -> bool {
        true
    }

    fn label(&self, value: &OAuthValue) -> Option<String> {
        value.meta_str("email").map(str::to_string)
    }

    async fn refresh(&self, value: OAuthValue) -> FlowResult<OAuthValue> {
        self.refresh_inner(&value).await
    }

    async fn revoke(&self, value: OAuthValue) -> FlowResult<()> {
        let form = pkce::form_encode(&[("token", value.refresh.as_str())]);
        let response = self
            .ctx
            .http
            .post(REVOKE_URL)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .timeout(Duration::from_secs(5))
            .body(form)
            .send()
            .await
            .map_err(|e| FlowError::new(e.to_string()))?;
        if response.status().as_u16() == 200 {
            Ok(())
        } else {
            Err(FlowError::new(format!(
                "Google revoke failed: HTTP {}",
                response.status().as_u16()
            )))
        }
    }

    async fn authorize(
        &self,
        _answer: FormAnswer,
        scope: CancellationToken,
    ) -> FlowResult<AuthorizeResult> {
        let reconsent = match &self.storage {
            Some(storage) => storage
                .get(RECONSENT_KEY)
                .await
                .ok()
                .flatten()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            None => false,
        };
        let nonce = pkce::random_state();
        let key = generate_key().map_err(FlowError::new)?;
        let state = pkce::random_state();
        let pkce_pair = pkce::base64_pkce(32);
        let (once, rx) = Once::<FlowResult<Received<String>>>::new();
        let submit_once = once.clone();
        let expected_state = state.clone();
        let handler: Handler = Arc::new(move |request: Request| {
            let once = once.clone();
            let state = expected_state.clone();
            Box::pin(async move {
                let options = CallbackPageOptions::provider(PLAN_NAME);
                if request.method != "GET" || request.path != CALLBACK_PATH {
                    return Some(Response::new(404, ""));
                }
                // Only a matching state settles the sign-in (`ignoreStateMismatch`):
                // a stray request (stale tab, prefetch) must not end it.
                if request.param("state").as_deref() != Some(state.as_str()) {
                    return Some(Response::html(
                        400,
                        page::error("This link belongs to a different sign-in", &options),
                    ));
                }
                if let Some(error) = callback_error(&request) {
                    once.complete(Err(FlowError::new(error.clone())));
                    return Some(Response::html(400, page::error(&error, &options)));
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
        let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        let mut params = vec![
            ("client_id", CLIENT_ID.to_string()),
            ("redirect_uri", redirect.clone()),
            ("response_type", "code".to_string()),
            ("scope", format!("openid email profile {QUOTA_SCOPE}")),
            ("access_type", "offline".to_string()),
            ("code_challenge", pkce_pair.challenge.clone()),
            ("code_challenge_method", "S256".to_string()),
            ("state", state.clone()),
            ("nonce", nonce.clone()),
        ];
        // Omit prompt, unless the last sign-in came back without a refresh token.
        if reconsent {
            params.push(("prompt", "consent".to_string()));
        }
        let url = format!("{AUTH_URL}?{}", pkce::form_encode(&params));
        let flow = self.clone_shallow();
        let verifier = pkce_pair.verifier.clone();
        let callback = async move {
            let received = await_deferred(rx).await?;
            let Received {
                value: code,
                responder,
            } = received;
            let result = flow.sign_in(&code, &redirect, &verifier, &nonce, key).await;
            let options = CallbackPageOptions::provider(PLAN_NAME);
            let page_response = match &result {
                Ok(_) => Response::html(200, page::success(&options)),
                Err(error) => Response::html(400, page::error(&error.message, &options)),
            };
            Received::<()>::respond(responder, page_response);
            result
        };
        let submit = crate::credentials::redirect::submit(state, submit_once, |code, _params| {
            Received::pasted(code)
        });
        Ok(
            AuthorizeResult::auto(url, "Complete Google sign-in in your browser.", callback)
                .with_submit(submit),
        )
    }
}

impl GoogleAIPlan {
    fn clone_shallow(&self) -> Self {
        Self {
            ctx: self.ctx.clone(),
            storage: self.storage.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_key_signs_a_verifiable_proof() {
        let key = generate_key().unwrap();
        assert_eq!(key.kty, "EC");
        assert_eq!(key.crv, "P-256");
        let text = proof(&key, TOKEN_URL, "jti-1", 1_700_000_000, Some("n-0")).unwrap();
        let parts: Vec<&str> = text.split('.').collect();
        assert_eq!(parts.len(), 3);
        let header: Value = serde_json::from_slice(&b64_decode(parts[0]).unwrap()).unwrap();
        assert_eq!(header["typ"], "dpop+jwt");
        assert_eq!(header["alg"], "ES256");
        assert_eq!(header["jwk"]["x"], key.x);
        let claims: Value = serde_json::from_slice(&b64_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["htm"], "POST");
        assert_eq!(claims["htu"], TOKEN_URL);
        assert_eq!(claims["nonce"], "n-0");
        assert_eq!(b64_decode(parts[2]).unwrap().len(), 64);
    }
}

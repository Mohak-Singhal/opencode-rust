//! ChatGPT token refresh, credential parsing and ID-token verification
//! (extracted from `chatgpt.rs`; re-exported at `chatgpt::`).

use serde_json::{Value, json};

use super::{METHOD_ID, NON_RETRYABLE_SHARING_CODES, RESOURCE, form_headers};
use crate::credentials::http::{FlowContext, str_field};
use crate::credentials::integration::{FlowError, FlowResult};
use crate::credentials::pkce;
use crate::credentials::{Metadata, OAuthValue, now_ms};

/// What a refresh fails with when OpenAI rejects the refresh token (`invalid_grant`).
pub const REFRESH_REJECTED: &str =
    "This ChatGPT sign-in has expired or was revoked. Connect again.";

/// `refresh(value)`: requires `metadata.clientID`.
pub async fn refresh(
    ctx: &FlowContext,
    token_url: &str,
    value: &OAuthValue,
) -> FlowResult<OAuthValue> {
    let metadata = value.metadata.as_ref();
    let client_id = metadata
        .and_then(|m| m.get("clientID"))
        .and_then(Value::as_str);
    let scopes = metadata.and_then(|m| m.get("scopes"));
    let scopes_ok = match scopes {
        None => true,
        Some(Value::Array(items)) => items.iter().all(Value::is_string),
        Some(_) => false,
    };
    let (Some(client_id), true) = (client_id, scopes_ok) else {
        return Err(FlowError::new(
            "This ChatGPT connection has no registered client ID. Connect again.",
        ));
    };
    let body = pkce::form_encode(&[
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", &value.refresh),
        ("resource", RESOURCE),
    ]);
    // OpenAI answers invalid_grant when the refresh token expired or was revoked (`request(..., rejected)`).
    let response = form_headers(ctx, ctx.http.post(token_url))
        .body(body)
        .send()
        .await
        .map_err(crate::credentials::http::transport)?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let invalid_grant = serde_json::from_str::<Value>(&text).ok().is_some_and(|v| {
            v.as_object()
                .and_then(|o| o.get("error"))
                .and_then(Value::as_str)
                == Some("invalid_grant")
        });
        if invalid_grant {
            return Err(FlowError::new(REFRESH_REJECTED));
        }
        return Err(FlowError::new(format!(
            "Request failed: {}",
            status.as_u16()
        )));
    }
    let tokens: Value = response
        .json()
        .await
        .map_err(crate::credentials::http::transport)?;
    let scopes: Option<Vec<String>> = scopes.and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(|s| s.as_str().map(String::from))
            .collect()
    });
    credential(&tokens, client_id, scopes)
}

/// Builds the stored credential: `{access, refresh, expires: now + (expires_in ?? 3600) s, metadata: {clientID, scopes}}`.
pub fn credential(
    tokens: &Value,
    client_id: &str,
    scopes: Option<Vec<String>>,
) -> FlowResult<OAuthValue> {
    let access = str_field(tokens, "access_token")
        .ok_or_else(|| FlowError::new("Invalid token response"))?;
    let refresh = str_field(tokens, "refresh_token")
        .ok_or_else(|| FlowError::new("Invalid token response"))?;
    let expires_in = tokens
        .get("expires_in")
        .and_then(Value::as_f64)
        .unwrap_or(3600.0);
    let scopes: Vec<String> = match str_field(tokens, "scope") {
        Some(scope) => scope
            .split(' ')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        None => scopes.unwrap_or_default(),
    };
    let mut metadata = Metadata::new();
    metadata.insert("clientID".into(), json!(client_id));
    metadata.insert("scopes".into(), json!(scopes));
    Ok(OAuthValue {
        method_id: METHOD_ID.into(),
        refresh,
        access,
        expires: (now_ms() as f64 + expires_in * 1000.0).max(0.0) as u64,
        metadata: Some(metadata),
    })
}

/// Verifies the ID token against the issuer JWKS (RS256, `iss`, `aud`, required `exp`/`nonce`/`sub`, nonce
/// match). Any failure → `"ChatGPT sign-in returned an invalid ID token."`.
pub async fn verify_id_token(
    ctx: &FlowContext,
    token: &str,
    client_id: &str,
    nonce: &str,
    issuer: &str,
    jwks_url: &str,
) -> FlowResult<()> {
    let invalid = || FlowError::new("ChatGPT sign-in returned an invalid ID token.");
    let response = ctx.http.get(jwks_url).send().await.map_err(|_| invalid())?;
    if !response.status().is_success() {
        return Err(invalid());
    }
    let jwks: Value = response.json().await.map_err(|_| invalid())?;
    verify_id_token_with_jwks(token, &jwks, client_id, nonce, issuer, now_ms() / 1000)
        .map(|_| ())
        .map_err(|_| invalid())
}

/// Offline part of [`verify_id_token`]; `now` in epoch seconds. Returns the failure reason.
pub fn verify_id_token_with_jwks(
    token: &str,
    jwks: &Value,
    client_id: &str,
    nonce: &str,
    issuer: &str,
    now: u64,
) -> Result<Value, String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err("malformed token".into());
    }
    let header: Value = pkce::base64url_decode(parts[0])
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or("invalid header")?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err("unexpected alg".into());
    }
    let kid = header.get("kid").and_then(Value::as_str);
    let signature = pkce::base64url_decode(parts[2]).ok_or("invalid signature encoding")?;
    let message = format!("{}.{}", parts[0], parts[1]);
    let keys = jwks
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("invalid JWKS")?;
    let candidates: Vec<&Value> = keys
        .iter()
        .filter(|k| k.get("kty").and_then(Value::as_str) == Some("RSA"))
        .filter(|k| {
            k.get("alg")
                .and_then(Value::as_str)
                .is_none_or(|a| a == "RS256")
        })
        .filter(|k| {
            k.get("use")
                .and_then(Value::as_str)
                .is_none_or(|u| u == "sig")
        })
        .filter(|k| kid.is_none_or(|kid| k.get("kid").and_then(Value::as_str) == Some(kid)))
        .collect();
    if candidates.is_empty() {
        return Err("no matching key".into());
    }
    let verified = candidates.iter().any(|key| {
        let (Some(n), Some(e)) = (
            key.get("n")
                .and_then(Value::as_str)
                .and_then(pkce::base64url_decode),
            key.get("e")
                .and_then(Value::as_str)
                .and_then(pkce::base64url_decode),
        ) else {
            return false;
        };
        ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
            .verify(
                &ring::signature::RSA_PKCS1_2048_8192_SHA256,
                message.as_bytes(),
                &signature,
            )
            .is_ok()
    });
    if !verified {
        return Err("signature verification failed".into());
    }
    let claims = pkce::jwt_claims(token).ok_or("invalid claims")?;
    if claims.get("iss").and_then(Value::as_str) != Some(issuer) {
        return Err("unexpected iss".into());
    }
    let audience_ok = match claims.get("aud") {
        Some(Value::String(aud)) => aud == client_id,
        Some(Value::Array(items)) => items.iter().any(|a| a.as_str() == Some(client_id)),
        _ => false,
    };
    if !audience_ok {
        return Err("unexpected aud".into());
    }
    let exp = claims
        .get("exp")
        .and_then(Value::as_f64)
        .ok_or("missing exp")?;
    if exp <= now as f64 {
        return Err("expired".into());
    }
    if let Some(nbf) = claims.get("nbf")
        && nbf.as_f64().is_none_or(|nbf| nbf > now as f64)
    {
        return Err("not yet valid".into());
    }
    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .ok_or("missing sub")?;
    if sub.trim().is_empty() {
        return Err("ID token subject is missing".into());
    }
    if claims.get("nonce").and_then(Value::as_str) != Some(nonce) {
        return Err("ID token nonce does not match this sign-in attempt".into());
    }
    Ok(claims)
}

/// Whether a session retry must be forbidden for a ChatGPT token-sharing failure body.
pub fn forbids_retry(body: Option<&str>) -> bool {
    body.is_some_and(|body| {
        NON_RETRYABLE_SHARING_CODES
            .iter()
            .any(|code| body.contains(code))
    })
}

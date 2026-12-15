//! OIDC token renewal for identities (`identity/oidc.ts` refresh path):
//! discovery, refresh grant, and credential rotation.

use std::time::Duration;

use oc_ai::credentials::OAuthValue;
use oc_config::schema::{IdentityInfo, IdentityToken};
use serde_json::{Map, Value};

use super::{
    DEFAULT_SCOPE, IdentityError, IdentityService, METHOD, REFRESH_AHEAD_MS, RefreshFailure,
    UNKNOWN_LIFETIME_MS, expiry, integration_id, invalidated, oauth_value, owns,
    to_credential_value,
};

impl IdentityService {
    pub(super) async fn oidc_token(
        &self,
        id: &str,
        identity: &IdentityInfo,
    ) -> Result<String, IdentityError> {
        let IdentityInfo::Oidc {
            issuer: _,
            client_id: _,
            token: token_kind,
            ..
        } = identity
        else {
            unreachable!("oidc_token called for a command identity")
        };
        let integration = integration_id(id);
        let saved = self
            .store
            .list(&integration)
            .await
            .map_err(|e| Self::token_error(identity, id, e.to_string()))?
            .into_iter()
            .last()
            .and_then(|row| oauth_value(&row.value).map(|value| (row.id.clone(), value)));
        let Some((saved_id, saved_value)) = saved else {
            return Err(Self::sign_in_required(identity, id, None));
        };
        if !owns(identity, &to_credential_value(&saved_value)) {
            return Err(Self::sign_in_required(
                identity,
                id,
                Some("The saved sign-in is for a different identity provider".into()),
            ));
        }
        let now = oc_storage::db::now_ms();
        let due = |value: &OAuthValue, now: i64| {
            value.expires != 0 && value.expires <= (now + REFRESH_AHEAD_MS) as u64
        };
        let value = if due(&saved_value, now) {
            let lock = self.lock_for(id);
            let _guard = lock.lock().await;
            // Re-read under the lock: another process may have renewed meanwhile.
            let current = self
                .store
                .list(&integration)
                .await
                .ok()
                .and_then(|rows| rows.into_iter().last())
                .and_then(|row| oauth_value(&row.value));
            match current {
                Some(current)
                    if owns(identity, &to_credential_value(&current))
                        && current
                            .metadata
                            .as_ref()
                            .and_then(|m| m.get("rejected"))
                            .and_then(Value::as_bool)
                            != Some(true)
                        && !due(&current, oc_storage::db::now_ms()) =>
                {
                    current
                }
                _ => {
                    let current_id = saved_id.clone();
                    match self.refresh_oidc(identity, &saved_value).await {
                        Ok(renewed) => {
                            self.store
                                .update(
                                    &current_id,
                                    oc_ai::credentials::store::CredentialUpdate {
                                        label: None,
                                        value: Some(to_credential_value(&renewed)),
                                    },
                                )
                                .await
                                .map_err(|e| {
                                    Self::token_error(
                                        identity,
                                        id,
                                        format!("renewing the token failed: {e}"),
                                    )
                                })?;
                            self.store
                                .get(&current_id)
                                .await
                                .ok()
                                .flatten()
                                .and_then(|row| oauth_value(&row.value))
                                .unwrap_or(renewed)
                        }
                        Err(RefreshFailure::Rejected(_reason)) => {
                            // Only the version the IdP refused is invalidated,
                            // never one another process renewed meanwhile: the
                            // lock above makes this process's read current.
                            let cleared = invalidated(&saved_value);
                            let _ = self
                                .store
                                .update(
                                    &current_id,
                                    oc_ai::credentials::store::CredentialUpdate {
                                        label: None,
                                        value: Some(to_credential_value(&cleared)),
                                    },
                                )
                                .await;
                            cleared
                        }
                        Err(RefreshFailure::Failed(detail)) => {
                            return Err(Self::token_error(
                                identity,
                                id,
                                format!("renewing the token failed: {detail}"),
                            ));
                        }
                    }
                }
            }
        } else {
            saved_value
        };
        if !owns(identity, &to_credential_value(&value)) {
            return Err(Self::sign_in_required(identity, id, None));
        }
        if value
            .metadata
            .as_ref()
            .and_then(|m| m.get("rejected"))
            .and_then(Value::as_bool)
            == Some(true)
        {
            return Err(Self::sign_in_required(
                identity,
                id,
                Some("The sign-in expired".into()),
            ));
        }
        if *token_kind != Some(IdentityToken::Id) {
            return Ok(value.access.clone());
        }
        let id_token = value
            .metadata
            .as_ref()
            .and_then(|m| m.get("idToken"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        let Some(id_token) = id_token else {
            return Err(Self::sign_in_required(
                identity,
                id,
                Some("The identity provider returned no ID token".into()),
            ));
        };
        if expiry(&id_token).unwrap_or(0) <= oc_storage::db::now_ms() {
            return Err(Self::sign_in_required(
                identity,
                id,
                Some("The ID token expired".into()),
            ));
        }
        Ok(id_token)
    }

    async fn refresh_oidc(
        &self,
        identity: &IdentityInfo,
        current: &OAuthValue,
    ) -> Result<OAuthValue, RefreshFailure> {
        let IdentityInfo::Oidc {
            issuer,
            client_id,
            client_secret,
            scope,
            ..
        } = identity
        else {
            unreachable!()
        };
        let current_value = to_credential_value(current);
        if !owns(identity, &current_value) {
            return Err(RefreshFailure::Failed(format!(
                "The credential wasn't issued by {issuer} for this client"
            )));
        }
        if current.refresh.is_empty() {
            return Err(RefreshFailure::Rejected("no refresh token".into()));
        }
        let token_endpoint = self
            .discover_token_endpoint(identity)
            .await
            .map_err(RefreshFailure::Failed)?;
        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", current.refresh.as_str()),
            ("client_id", client_id.as_str()),
            ("scope", scope.as_deref().unwrap_or(DEFAULT_SCOPE)),
        ];
        if let Some(secret) = client_secret.as_deref() {
            form.push(("client_secret", secret));
        }
        let response = self
            .http
            .post(&token_endpoint)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(15))
            .body(oc_ai::credentials::pkce::form_encode(&form))
            .send()
            .await
            .map_err(|e| RefreshFailure::Failed(e.to_string()))?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            let parsed: Option<Value> = serde_json::from_str(&text).ok();
            let field = |key: &str| {
                parsed
                    .as_ref()
                    .and_then(|p| p.get(key))
                    .and_then(Value::as_str)
                    .map(String::from)
            };
            let code = field("error");
            let reason = field("error_description")
                .or_else(|| field("detail"))
                .or_else(|| field("error"))
                .unwrap_or_else(|| format!("HTTP {status}"));
            if matches!(
                code.as_deref(),
                Some("invalid_grant" | "invalid_client" | "unauthorized_client")
            ) {
                return Err(RefreshFailure::Rejected(reason));
            }
            return Err(RefreshFailure::Failed(reason));
        }
        let tokens: Value = serde_json::from_str(&text)
            .map_err(|e| RefreshFailure::Failed(format!("Invalid token response: {e}")))?;
        to_credential(identity, current, &tokens)
    }

    /// The issuer's discovery document, issuer-matched (`discover` in oidc.ts).
    pub(crate) async fn discover_metadata(&self, identity: &IdentityInfo) -> Result<Value, String> {
        let IdentityInfo::Oidc { issuer, name, .. } = identity else {
            unreachable!()
        };
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let fail = || format!("No OpenID configuration found for {name} at {issuer}");
        let response = self
            .http
            .get(&url)
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| fail())?;
        if !response.status().is_success() {
            return Err(fail());
        }
        let body: Value = response.json().await.map_err(|_| fail())?;
        let found = body
            .get("issuer")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if found.trim_end_matches('/') != issuer.trim_end_matches('/') {
            return Err(fail());
        }
        Ok(body)
    }

    /// `IdentityOidc.refresh` for the OAuth method: a rejected refresh fails
    /// with the IdP's reason; the credential invalidation itself is the
    /// identity service's, on its token path.
    pub(crate) async fn refresh_for_method(
        &self,
        identity: &IdentityInfo,
        current: &OAuthValue,
    ) -> Result<OAuthValue, String> {
        self.refresh_oidc(identity, current)
            .await
            .map_err(|e| match e {
                RefreshFailure::Rejected(reason) | RefreshFailure::Failed(reason) => reason,
            })
    }

    async fn discover_token_endpoint(&self, identity: &IdentityInfo) -> Result<String, String> {
        let IdentityInfo::Oidc { issuer, name, .. } = identity else {
            unreachable!()
        };
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let response = self
            .http
            .get(&url)
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "No OpenID configuration found for {name} at {issuer}"
            ));
        }
        let body: Value = response
            .json()
            .await
            .map_err(|_| format!("No OpenID configuration found for {name} at {issuer}"))?;
        let found_issuer = body
            .get("issuer")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if found_issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
            return Err(format!(
                "No OpenID configuration found for {name} at {issuer}"
            ));
        }
        body.get("token_endpoint")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("No OpenID configuration found for {name} at {issuer}"))
    }
}

pub(super) fn to_credential(
    identity: &IdentityInfo,
    previous: &OAuthValue,
    tokens: &Value,
) -> Result<OAuthValue, RefreshFailure> {
    let IdentityInfo::Oidc {
        issuer,
        client_id,
        token: token_kind,
        ..
    } = identity
    else {
        unreachable!()
    };
    let access = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| RefreshFailure::Failed("Invalid token response".into()))?
        .to_string();
    let now = oc_storage::db::now_ms();
    let refresh = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| previous.refresh.clone());
    let previous_id_token = previous
        .metadata
        .as_ref()
        .and_then(|m| m.get("idToken"))
        .and_then(Value::as_str)
        .filter(|t| expiry(t).unwrap_or(0) > now)
        .map(str::to_string);
    let id_token = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(previous_id_token);
    let access_expiry = match tokens.get("expires_in").and_then(Value::as_f64) {
        Some(secs) if secs > 0.0 => now + (secs * 1000.0) as i64,
        _ => expiry(&access).unwrap_or(if refresh.is_empty() {
            0
        } else {
            now + UNKNOWN_LIFETIME_MS
        }),
    };
    let id_expiry = if *token_kind == Some(IdentityToken::Id) {
        id_token.as_deref().and_then(expiry).unwrap_or(0)
    } else {
        0
    };
    let expires = if access_expiry != 0 && id_expiry != 0 {
        access_expiry.min(id_expiry)
    } else {
        access_expiry.max(id_expiry)
    };
    let mut metadata = Map::new();
    metadata.insert("issuer".into(), Value::String(issuer.clone()));
    metadata.insert("client_id".into(), Value::String(client_id.clone()));
    if let Some(scope) = tokens.get("scope").and_then(Value::as_str) {
        metadata.insert("scope".into(), Value::String(scope.to_string()));
    }
    if let Some(id_token) = &id_token {
        metadata.insert("idToken".into(), Value::String(id_token.clone()));
    }
    Ok(OAuthValue {
        method_id: METHOD.into(),
        access,
        refresh,
        expires: expires.max(0) as u64,
        metadata: Some(metadata),
    })
}

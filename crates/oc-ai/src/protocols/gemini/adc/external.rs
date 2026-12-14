//! `external_account` credentials (workload and workforce identity federation) as
//! `google-auth-library` 10.5.0 implements them: `BaseExternalAccountClient` (STS token exchange,
//! service account impersonation, `workforce_pool_user_project`) with the subject token from an
//! identity pool source (`IdentityPoolClient`: file, URL or X.509 certificate), AWS
//! (`AwsClient`: a signed `GetCallerIdentity` request) or an executable (`PluggableAuthClient`).

use super::{Cached, Ctx, Request, js_string, now_ms, oauth_error, opt, opt_str, send};
use crate::protocols::bedrock_converse::sigv4::encode_uri_component;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;

mod aws;
mod certificate;
mod executable;

use aws::*;
use certificate::*;
use executable::*;

const DEFAULT_SCOPE: &str = super::SCOPE;
const STS_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const STS_REQUEST_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const WORKFORCE_AUDIENCE: &str =
    r"//iam\.googleapis\.com/locations/[^/]+/workforcePools/[^/]+/providers/.+";

/// The subject token source.
enum Source {
    File {
        path: String,
        format: Format,
    },
    Url {
        url: String,
        headers: Option<serde_json::Map<String, Value>>,
        format: Format,
    },
    Certificate(Certificate),
    Aws(Aws),
    Executable(Executable),
}

#[derive(Clone)]
enum Format {
    Text,
    Json(String),
}

pub struct External {
    audience: String,
    subject_token_type: Option<String>,
    token_url: String,
    client_auth: Option<(String, Option<String>)>,
    scopes: Vec<String>,
    impersonation_url: Option<String>,
    lifetime: Value,
    config_lifetime: bool,
    workforce_pool_user_project: Option<String>,
    quota_project: Option<String>,
    universe: String,
    source: Source,
    cached: Option<Cached>,
    /// The mTLS client of a certificate source (set when the subject token is read).
    mtls: Option<reqwest::Client>,
}

impl External {
    /// `ExternalAccountClient.fromJSON` and the client constructors' validation.
    pub fn from_json(json: &Value, ctx: &Ctx) -> Result<External, String> {
        let _ = ctx;
        let universe = opt_str(json, "universe_domain").unwrap_or_else(|| "googleapis.com".into());
        let token_url = opt(json, "token_url")
            .map(js_string)
            .unwrap_or_else(|| format!("https://sts.{universe}/v1/token"));
        let client_auth =
            opt_str(json, "client_id").map(|id| (id, opt(json, "client_secret").map(js_string)));
        let audience = opt(json, "audience")
            .map(js_string)
            .ok_or("Cannot read properties of undefined (reading 'match')")?;
        let workforce_pool_user_project = opt_str(json, "workforce_pool_user_project");
        if workforce_pool_user_project.is_some()
            && !regex::Regex::new(WORKFORCE_AUDIENCE)
                .unwrap()
                .is_match(&audience)
        {
            return Err(
                "workforcePoolUserProject should not be set for non-workforce pool credentials."
                    .into(),
            );
        }
        let impersonation = opt(json, "service_account_impersonation")
            .cloned()
            .unwrap_or(Value::Null);
        let requested_lifetime = opt(&impersonation, "token_lifetime_seconds")
            .filter(|v| super::truthy(v))
            .cloned();
        let config_lifetime = requested_lifetime.is_some();
        let source = match json.get("credential_source") {
            Some(cs) if cs.get("environment_id").is_some_and(super::truthy) => {
                Source::Aws(Aws::from_json(json)?)
            }
            Some(cs) if cs.get("executable").is_some_and(super::truthy) => {
                Source::Executable(Executable::from_json(cs)?)
            }
            _ => identity_pool(json)?,
        };
        Ok(External {
            audience,
            subject_token_type: opt(json, "subject_token_type").map(js_string),
            token_url,
            client_auth,
            scopes: vec![DEFAULT_SCOPE.to_string()],
            impersonation_url: opt(json, "service_account_impersonation_url")
                .map(js_string)
                .filter(|s| !s.is_empty()),
            lifetime: requested_lifetime.unwrap_or_else(|| json!(3600)),
            config_lifetime,
            workforce_pool_user_project,
            quota_project: opt(json, "quota_project_id").map(js_string),
            universe,
            source,
            cached: None,
            mtls: None,
        })
    }

    pub fn universe(&self) -> String {
        self.universe.clone()
    }

    pub fn quota_project(&self) -> Option<String> {
        self.quota_project.clone()
    }

    fn source_type(&self) -> &'static str {
        match self.source {
            Source::File { .. } => "file",
            Source::Url { .. } => "url",
            Source::Certificate(_) => "certificate",
            Source::Aws(_) => "aws",
            Source::Executable(_) => "executable",
        }
    }

    /// `getServiceAccountEmail`.
    fn service_account_email(&self) -> Result<Option<String>, String> {
        let Some(url) = &self.impersonation_url else {
            return Ok(None);
        };
        if url.chars().count() > 256 {
            return Err(format!("URL is too long: {url}"));
        }
        Ok(
            regex::Regex::new(r"serviceAccounts/([^:]+):generateAccessToken$")
                .unwrap()
                .captures(url)
                .map(|c| c[1].to_string()),
        )
    }

    /// `getAccessToken()`: the cached token until 5 minutes before it expires.
    pub async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(cached) = &self.cached
            && !cached.expiring()
        {
            return cached
                .access_token
                .clone()
                .ok_or_else(|| "empty token".to_string());
        }
        let cached = self.refresh(ctx).await?;
        let token = cached.access_token.clone();
        self.cached = Some(cached);
        token.ok_or_else(|| "Google ADC returned an empty access token".to_string())
    }

    /// `#internalRefreshAccessTokenAsync`.
    async fn refresh(&mut self, ctx: &Ctx) -> Result<Cached, String> {
        let subject_token = self.subject_token(ctx).await?;
        let scope = if self.impersonation_url.is_some() {
            DEFAULT_SCOPE.to_string()
        } else {
            self.scopes.join(" ")
        };
        let mut fields: Vec<(String, String)> = vec![
            ("grant_type".into(), STS_GRANT_TYPE.into()),
            ("audience".into(), self.audience.clone()),
        ];
        fields.push(("scope".into(), scope));
        fields.push(("requested_token_type".into(), STS_REQUEST_TOKEN_TYPE.into()));
        fields.push(("subject_token".into(), subject_token));
        if let Some(kind) = &self.subject_token_type {
            fields.push(("subject_token_type".into(), kind.clone()));
        }
        if self.client_auth.is_none()
            && let Some(project) = &self.workforce_pool_user_project
        {
            fields.push((
                "options".into(),
                json!({"userProject": project}).to_string(),
            ));
        }
        // `removeUndefinedValuesInObject` also drops the string "undefined".
        fields.retain(|(_, v)| v != "undefined");
        let metrics = format!(
            "gl-node/{} auth/{} google-byoid-sdk source/{} sa-impersonation/{} config-lifetime/{}",
            super::NODE_VERSION,
            super::LIBRARY_VERSION,
            self.source_type(),
            self.impersonation_url.is_some(),
            self.config_lifetime
        );
        let mut request = Request::new(reqwest::Method::POST, self.token_url.clone())
            .retry()
            .form(fields)
            .header("x-goog-api-client", metrics);
        if let Some((id, secret)) = &self.client_auth {
            let basic = base64::engine::general_purpose::STANDARD
                .encode(format!("{id}:{}", secret.clone().unwrap_or_default()));
            request = request.header("authorization", format!("Basic {basic}"));
        }
        let http = self.mtls.clone().unwrap_or_else(|| ctx.http.clone());
        let response = send(&http, &request).await.map_err(oauth_error)?;
        let sts_token = response
            .data
            .get("access_token")
            .map(js_string)
            .unwrap_or_else(|| "undefined".into());
        if let Some(url) = &self.impersonation_url {
            let request = Request::new(reqwest::Method::POST, url.clone())
                .retry()
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {sts_token}"))
                .json(json!({"scope": self.scopes, "lifetime": format!("{}s", js_string(&self.lifetime))}));
            let response = send(&http, &request).await.map_err(|e| e.message)?;
            let expiry = response
                .data
                .get("expireTime")
                .and_then(Value::as_str)
                .and_then(crate::js_date::parse)
                .unwrap_or(f64::NAN);
            return Ok(Cached {
                access_token: response.data.get("accessToken").map(js_string),
                expiry_date: Some(expiry),
            });
        }
        let expires_in = response
            .data
            .get("expires_in")
            .and_then(Value::as_f64)
            .filter(|e| *e != 0.0);
        Ok(Cached {
            access_token: response.data.get("access_token").map(js_string),
            expiry_date: expires_in.map(|e| now_ms() + e * 1000.0),
        })
    }

    /// `retrieveSubjectToken`.
    async fn subject_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        let email = self.service_account_email();
        let audience = self.audience.clone();
        let token_type = self.subject_token_type.clone();
        match &mut self.source {
            Source::File { path, format } => file_token(path, format),
            Source::Url {
                url,
                headers,
                format,
            } => {
                let mut request = Request::new(reqwest::Method::GET, url.clone()).retry();
                for (k, v) in headers.iter().flatten() {
                    request = request.header(k, js_string(v));
                }
                let response = send(&ctx.http, &request).await.map_err(|e| e.message)?;
                let token = match format {
                    Format::Text => response.data,
                    Format::Json(field) => response
                        .data
                        .get(field.as_str())
                        .cloned()
                        .unwrap_or(Value::Null),
                };
                if !super::truthy(&token) {
                    return Err(
                        "Unable to parse the subject_token from the credential_source URL".into(),
                    );
                }
                Ok(js_string(&token))
            }
            Source::Certificate(certificate) => {
                let (token, client) = certificate.subject_token(ctx)?;
                self.mtls = Some(client);
                Ok(token)
            }
            Source::Aws(aws) => aws.subject_token(ctx, &audience).await,
            Source::Executable(executable) => {
                executable
                    .subject_token(ctx, &audience, token_type.as_deref(), email?.as_deref())
                    .await
            }
        }
    }
}

/// `IdentityPoolClient` construction.
fn identity_pool(json: &Value) -> Result<Source, String> {
    let source = opt(json, "credential_source")
        .ok_or("A credential source or subject token supplier must be specified.")?;
    let format_opts = opt(source, "format").cloned().unwrap_or(Value::Null);
    let format_type = opt(&format_opts, "type")
        .map(js_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "text".into());
    let field = opt_str(&format_opts, "subject_token_field_name");
    let format = match format_type.as_str() {
        "text" => Format::Text,
        "json" => Format::Json(
            field.ok_or("Missing subject_token_field_name for JSON credential_source format")?,
        ),
        other => return Err(format!("Invalid credential_source format \"{other}\"")),
    };
    let file = opt(source, "file").filter(|v| super::truthy(v));
    let url = opt(source, "url").filter(|v| super::truthy(v));
    let certificate = opt(source, "certificate").filter(|v| super::truthy(v));
    let invalid = "No valid Identity Pool \"credential_source\" provided, must be either file, url, or certificate.";
    match (file, url, certificate) {
        (Some(file), None, None) => Ok(Source::File {
            path: js_string(file),
            format,
        }),
        (None, Some(url), None) => Ok(Source::Url {
            url: js_string(url),
            headers: opt(source, "headers").and_then(|h| h.as_object().cloned()),
            format,
        }),
        (None, None, Some(certificate)) => {
            Ok(Source::Certificate(Certificate::from_json(certificate)?))
        }
        _ => Err(invalid.into()),
    }
}

/// `FileSubjectTokenSupplier.getSubjectToken`.
fn file_token(path: &str, format: &Format) -> Result<String, String> {
    let real = oc_util::fs::canonicalize(path)
        .map_err(|e| format!("The file at {path} does not exist, or it is not a file. {e}"))?;
    if !std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "The file at {} does not exist, or it is not a file. ",
            real.display()
        ));
    }
    let raw = std::fs::read_to_string(&real).map_err(|e| e.to_string())?;
    let token = match format {
        Format::Text => Value::String(raw),
        Format::Json(field) => serde_json::from_str::<Value>(&raw)
            .map_err(|e| e.to_string())?
            .get(field.as_str())
            .cloned()
            .unwrap_or(Value::Null),
    };
    if !super::truthy(&token) {
        return Err("Unable to parse the subject_token from the credential_source file".into());
    }
    Ok(js_string(&token))
}

#[cfg(test)]
mod tests;

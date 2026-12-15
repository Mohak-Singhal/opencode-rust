//! Security-scheme credential application (`runtime.ts` auth half; extracted
//! from `runtime.rs`).

use base64::Engine;

use super::super::types::{ApiKeyLocation, Credential, Plan, SecurityScheme};
use super::{js_record, tool_error};
use crate::host::ToolCallError;

#[derive(Default)]
pub(super) struct AppliedAuth {
    pub(super) headers: Vec<(String, String)>,
    pub(super) query: Vec<(String, String)>,
}

pub(super) async fn resolve_auth(plan: &Plan) -> Result<AppliedAuth, ToolCallError> {
    if plan.security.is_empty() {
        return Ok(AppliedAuth::default());
    }
    let mut unavailable: Vec<String> = Vec::new();
    'alternatives: for requirement in &plan.security {
        if requirement.is_empty() {
            return Ok(AppliedAuth::default());
        }
        let mut credentials: Vec<(String, SecurityScheme, Credential)> = Vec::new();
        for (name, scopes) in requirement {
            let scheme = plan
                .schemes
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| s.clone());
            let (Some(scheme), Some(auth)) = (scheme, plan.auth.as_ref()) else {
                unavailable.push(name.clone());
                continue 'alternatives;
            };
            let context = crate::openapi::types::AuthContext {
                name: name.clone(),
                definition: scheme.clone(),
                scopes: scopes.clone(),
                operation: plan.operation.clone(),
            };
            match auth
                .resolve(context)
                .await
                .map_err(ToolCallError::Failure)?
            {
                None => {
                    unavailable.push(name.clone());
                    continue 'alternatives;
                }
                Some(credential) => credentials.push((name.clone(), scheme, credential)),
            }
        }
        return apply_credentials(credentials);
    }
    let mut unique: Vec<String> = Vec::new();
    for name in unavailable {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    Err(tool_error(format!(
        "{} {} requires authentication; no credential available for: {}.",
        plan.operation.method,
        plan.operation.path,
        unique.join(", ")
    )))
}

pub(super) fn apply_credentials(
    credentials: Vec<(String, SecurityScheme, Credential)>,
) -> Result<AppliedAuth, ToolCallError> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut query: Vec<(String, String)> = Vec::new();
    fn add(
        target: &mut Vec<(String, String)>,
        carrier: &str,
        name: String,
        value: String,
    ) -> Result<(), ToolCallError> {
        if target.iter().any(|(k, _)| *k == name) {
            return Err(tool_error(format!(
                "Authentication resolves multiple credentials for {carrier} '{name}'."
            )));
        }
        target.push((name, value));
        Ok(())
    }
    for (name, definition, credential) in credentials {
        match credential {
            Credential::Bearer { token } => add(
                &mut headers,
                "header",
                "authorization".into(),
                format!("Bearer {token}"),
            )?,
            Credential::Basic { username, password } => {
                let encoded = base64::engine::general_purpose::STANDARD
                    .encode(format!("{username}:{password}"));
                add(
                    &mut headers,
                    "header",
                    "authorization".into(),
                    format!("Basic {encoded}"),
                )?
            }
            Credential::Header { name, value } => {
                add(&mut headers, "header", name.to_lowercase(), value)?
            }
            Credential::ApiKey { value } => {
                let SecurityScheme::ApiKey {
                    name: parameter,
                    location,
                } = definition
                else {
                    return Err(tool_error(format!(
                        "Security scheme '{name}' is not an apiKey scheme; resolve a bearer, basic, or header credential for it."
                    )));
                };
                match location {
                    ApiKeyLocation::Cookie => {
                        return Err(tool_error(format!(
                            "Cookie authentication '{name}' is not supported."
                        )));
                    }
                    ApiKeyLocation::Header => {
                        add(&mut headers, "header", parameter.to_lowercase(), value)?
                    }
                    ApiKeyLocation::Query => add(&mut query, "query", parameter, value)?,
                }
            }
        }
    }
    Ok(AppliedAuth {
        headers: js_record(&headers),
        query: js_record(&query),
    })
}

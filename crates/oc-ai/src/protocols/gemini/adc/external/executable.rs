//! The executable subject-token source (`PluggableAuthClient`): running the command and validating its response.

use crate::protocols::gemini::adc::{Ctx, js_string, now_ms};
use serde_json::Value;
use std::time::Duration;

const SAML: &str = "urn:ietf:params:oauth:token-type:saml2";
const OIDC_ID_TOKEN: &str = "urn:ietf:params:oauth:token-type:id_token";
const OIDC_JWT: &str = "urn:ietf:params:oauth:token-type:jwt";

/// `PluggableAuthClient` / `PluggableAuthHandler`.
pub(super) struct Executable {
    pub(super) command: Vec<String>,
    timeout: Duration,
    output_file: Option<String>,
}

/// `ExecutableResponse`.
struct ExecutableResponse {
    version: f64,
    success: bool,
    expiration_time: Option<f64>,
    subject_token: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
}

impl ExecutableResponse {
    fn parse(json: &Value) -> Result<ExecutableResponse, String> {
        let version = json
            .get("version")
            .filter(|v| crate::protocols::gemini::adc::truthy(v))
            .ok_or("Executable response must contain a 'version' field.")?;
        let success = json
            .get("success")
            .ok_or("Executable response must contain a 'success' field.")?;
        let mut response = ExecutableResponse {
            version: version.as_f64().unwrap_or(f64::NAN),
            success: crate::protocols::gemini::adc::truthy(success),
            expiration_time: None,
            subject_token: None,
            error_code: None,
            error_message: None,
        };
        if response.success {
            response.expiration_time = json.get("expiration_time").and_then(Value::as_f64);
            let token_type = json
                .get("token_type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if ![SAML, OIDC_ID_TOKEN, OIDC_JWT].contains(&token_type) {
                return Err(format!(
                    "Executable response must contain a 'token_type' field when successful and it must be one of {OIDC_ID_TOKEN}, {OIDC_JWT}, or {SAML}."
                ));
            }
            let (key, message) = if token_type == SAML {
                (
                    "saml_response",
                    format!(
                        "Executable response must contain a 'saml_response' field when token_type={SAML}."
                    ),
                )
            } else {
                (
                    "id_token",
                    format!(
                        "Executable response must contain a 'id_token' field when token_type={OIDC_ID_TOKEN} or {OIDC_JWT}."
                    ),
                )
            };
            response.subject_token = Some(
                json.get(key)
                    .filter(|v| crate::protocols::gemini::adc::truthy(v))
                    .map(js_string)
                    .ok_or(message)?,
            );
        } else {
            response.error_code = Some(
                json.get("code")
                    .filter(|v| crate::protocols::gemini::adc::truthy(v))
                    .map(js_string)
                    .ok_or("Executable response must contain a 'code' field when unsuccessful.")?,
            );
            response.error_message = Some(
                json.get("message")
                    .filter(|v| crate::protocols::gemini::adc::truthy(v))
                    .map(js_string)
                    .ok_or(
                        "Executable response must contain a 'message' field when unsuccessful.",
                    )?,
            );
        }
        Ok(response)
    }

    fn expired(&self) -> bool {
        self.expiration_time
            .is_some_and(|t| t < (now_ms() / 1000.0).round())
    }
}

impl Executable {
    pub(super) fn from_json(source: &Value) -> Result<Executable, String> {
        let executable = source.get("executable").cloned().unwrap_or(Value::Null);
        let invalid = "No valid Pluggable Auth \"credential_source\" provided.";
        let command = executable
            .get("command")
            .filter(|v| crate::protocols::gemini::adc::truthy(v))
            .map(js_string)
            .ok_or(invalid)?;
        let timeout = match executable.get("timeout_millis") {
            None => 30_000.0,
            Some(v) => {
                // `null` compares as 0; other non-numbers as NaN, which passes the range check.
                let ms = v
                    .as_f64()
                    .unwrap_or(if v.is_null() { 0.0 } else { f64::NAN });
                if ms < 5000.0 || ms > 120_000.0 {
                    return Err("Timeout must be between 5000 and 120000 milliseconds.".into());
                }
                if ms.is_nan() { 1.0 } else { ms }
            }
        };
        let parts: Vec<String> = regex::Regex::new(r#"(?:[^\s"]+|"[^"]*")+"#)
            .expect("constant regex pattern is valid")
            .find_iter(&command)
            .map(|m| {
                let s = m.as_str();
                if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
                    s[1..s.len() - 1].to_string()
                } else {
                    s.to_string()
                }
            })
            .collect();
        if parts.is_empty() {
            return Err(format!(
                "Provided command: \"{command}\" could not be parsed."
            ));
        }
        Ok(Executable {
            command: parts,
            timeout: Duration::from_millis(timeout as u64),
            output_file: executable
                .get("output_file")
                .filter(|v| !v.is_null())
                .map(js_string),
        })
    }

    /// `retrieveCachedResponse`.
    fn cached(&self) -> Result<Option<ExecutableResponse>, String> {
        let Some(file) = self.output_file.as_ref().filter(|f| !f.is_empty()) else {
            return Ok(None);
        };
        let Ok(real) = oc_util::fs::canonicalize(file) else {
            return Ok(None);
        };
        if !std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_file()) {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&real).map_err(|e| e.to_string())?;
        if text.is_empty() {
            return Ok(None);
        }
        let json: Value = serde_json::from_str(&text)
            .map_err(|_| format!("The output file contained an invalid response: {text}"))?;
        let response = ExecutableResponse::parse(&json)?;
        Ok((!response.expired() && response.success).then_some(response))
    }

    /// `retrieveResponseFromExecutable`.
    async fn run(
        &self,
        ctx: &Ctx,
        vars: Vec<(&str, String)>,
    ) -> Result<ExecutableResponse, String> {
        let mut command = tokio::process::Command::new(&self.command[0]);
        command.args(&self.command[1..]);
        ctx.env.apply(&mut command);
        command.envs(vars);
        command
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(self.timeout, command.output())
            .await
            .map_err(|_| {
                "The executable failed to finish within the timeout specified.".to_string()
            })?
            .map_err(|e| e.to_string())?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        match output.status.code() {
            Some(0) => {
                let json: Value = serde_json::from_str(&text)
                    .map_err(|_| format!("The executable returned an invalid response: {text}"))?;
                ExecutableResponse::parse(&json)
            }
            code => Err(format!(
                "The executable failed with exit code: {} and error message: {text}.",
                code.map(|c| c.to_string()).unwrap_or_else(|| "null".into())
            )),
        }
    }

    /// `PluggableAuthClient.retrieveSubjectToken`.
    pub(super) async fn subject_token(
        &self,
        ctx: &Ctx,
        audience: &str,
        token_type: Option<&str>,
        email: Option<&str>,
    ) -> Result<String, String> {
        if ctx
            .env
            .var("GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES")
            .as_deref()
            != Some("1")
        {
            return Err("Pluggable Auth executables need to be explicitly allowed to run by setting the GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES environment Variable to 1.".into());
        }
        let mut response = if self.output_file.is_some() {
            self.cached()?
        } else {
            None
        };
        if response.is_none() {
            // `spawn` leaves out variables whose value is `undefined`.
            let mut vars = vec![("GOOGLE_EXTERNAL_ACCOUNT_AUDIENCE", audience.to_string())];
            if let Some(kind) = token_type {
                vars.push(("GOOGLE_EXTERNAL_ACCOUNT_TOKEN_TYPE", kind.to_string()));
            }
            vars.push(("GOOGLE_EXTERNAL_ACCOUNT_INTERACTIVE", "0".to_string()));
            if let Some(file) = &self.output_file {
                vars.push(("GOOGLE_EXTERNAL_ACCOUNT_OUTPUT_FILE", file.clone()));
            }
            if let Some(email) = email {
                vars.push((
                    "GOOGLE_EXTERNAL_ACCOUNT_IMPERSONATED_EMAIL",
                    email.to_string(),
                ));
            }
            response = Some(self.run(ctx, vars).await?);
        }
        let response = response.expect("response was filled in the loop above");
        if response.version > 1.0 {
            return Err(
                "Version of executable is not currently supported, maximum supported version is 1."
                    .into(),
            );
        }
        if !response.success {
            return Err(format!(
                "The executable failed with exit code: {} and error message: {}.",
                response.error_code.unwrap_or_default(),
                response.error_message.unwrap_or_default()
            ));
        }
        if self.output_file.is_some() && response.expiration_time.is_none() {
            return Err("The executable response must contain the `expiration_time` field for successful responses when an output_file has been specified in the configuration.".into());
        }
        if response.expired() {
            return Err("Executable response is expired.".into());
        }
        Ok(response.subject_token.unwrap_or_default())
    }
}

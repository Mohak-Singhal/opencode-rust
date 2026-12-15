//! Token-command identities: run the configured command, cache its token.

use oc_config::schema::IdentityInfo;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command as AsyncCommand;

use super::{
    COMMAND_MAX_OUTPUT, COMMAND_TIMEOUT, COMMAND_TTL_MS, CachedCommand, IdentityError,
    IdentityService, REFRESH_AHEAD_MS,
};

impl IdentityService {
    pub(super) async fn command_token(
        &self,
        id: &str,
        identity: &IdentityInfo,
    ) -> Result<String, IdentityError> {
        let IdentityInfo::Command { command, .. } = identity else {
            unreachable!()
        };
        let fail = |detail: String| IdentityError::Token {
            identity: id.to_string(),
            name: identity.name().to_string(),
            detail,
        };
        let key = serde_json::to_string(command).unwrap_or_default();
        let now = oc_storage::db::now_ms();
        {
            let cache = self.command_cache.lock();
            if let Some(cached) = cache.get(id)
                && cached.command == key
                && cached.expires > now + REFRESH_AHEAD_MS
            {
                return Ok(cached.token.clone());
            }
        }
        let Some(program) = command.first() else {
            return Err(fail("the command is empty".into()));
        };
        let child = AsyncCommand::new(program)
            .args(&command[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(_) => {
                return Err(fail(
                    "the command failed to start or did not finish within 60 seconds".into(),
                ));
            }
        };
        let mut stdout = child.stdout.take().expect("stdout piped");
        let reading = async {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = stdout.read(&mut chunk).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > COMMAND_MAX_OUTPUT {
                    return Err("output too large".to_string());
                }
            }
            Ok::<Vec<u8>, String>(buf)
        };
        let waited = tokio::time::timeout(COMMAND_TIMEOUT, async {
            let output = reading.await?;
            let status = child.wait().await.map_err(|e| e.to_string())?;
            Ok::<(Vec<u8>, std::process::ExitStatus), String>((output, status))
        })
        .await;
        let (output, status) = match waited {
            Ok(Ok(pair)) => pair,
            _ => {
                return Err(fail(
                    "the command failed to start or did not finish within 60 seconds".into(),
                ));
            }
        };
        if !status.success() {
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".to_string());
            return Err(fail(format!("the command exited with status {code}")));
        }
        let Some(parsed) = parse_command_output(&String::from_utf8_lossy(&output)) else {
            return Err(fail("the command printed no token".into()));
        };
        let expires = parsed.1.unwrap_or(now + COMMAND_TTL_MS);
        self.command_cache.lock().insert(
            id.to_string(),
            CachedCommand {
                command: key,
                token: parsed.0.clone(),
                expires,
            },
        );
        Ok(parsed.0)
    }
}

/// A command prints a bare token, or JSON with `token` and an optional
/// `expires_at` in ISO 8601 or Unix seconds.
fn parse_command_output(stdout: &str) -> Option<(String, Option<i64>)> {
    let text = stdout.trim();
    if !text.starts_with('{') {
        return (!text.is_empty()).then(|| (text.to_string(), None));
    }
    let parsed: Value = serde_json::from_str(text).ok()?;
    let token = parsed.get("token").and_then(Value::as_str)?;
    if token.is_empty() {
        return None;
    }
    let expires = match parsed.get("expires_at") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n.as_f64().map(|s| (s * 1000.0) as i64),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|t| t.timestamp_millis()),
        Some(_) => None,
    };
    Some((token.to_string(), expires))
}

#[cfg(test)]
mod tests {
    use super::parse_command_output;

    #[test]
    fn bare_and_json_outputs() {
        assert_eq!(
            parse_command_output("  tok123 \n"),
            Some(("tok123".into(), None))
        );
        assert_eq!(parse_command_output(""), None);
        assert_eq!(
            parse_command_output(r#"{"token":"abc","expires_at":2000000000}"#),
            Some(("abc".into(), Some(2_000_000_000_000)))
        );
        assert_eq!(
            parse_command_output(r#"{"token":"abc","expires_at":"2030-01-01T00:00:00Z"}"#),
            Some(("abc".into(), Some(1_893_456_000_000)))
        );
        assert_eq!(parse_command_output(r#"{"nope":1}"#), None);
    }
}

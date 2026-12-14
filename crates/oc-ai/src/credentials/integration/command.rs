//! [`Integrations`] command attempts: run a sign-in command, settle it, report and cancel.

use super::attempts::{AttemptTime, CommandAttempt, CommandAttemptStatus};
use super::methods::Method;
use super::{
    ATTEMPT_LIFETIME_MS, CommandAttemptState, IntegrationError, Integrations,
    TERMINAL_RETENTION_MS, Terminal, TerminalStatus,
};
use crate::credentials::CredentialValue;
use crate::credentials::store::CreateCredential;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

impl Integrations {
    /// `command.connect`: spawns the method's command (stdin ignored, env inherited); stderr becomes the
    /// status message; exit 0 with non-empty trimmed stdout stores a key credential.
    pub async fn connect_command(
        self: &Arc<Self>,
        integration_id: &str,
        method_id: &str,
        label: Option<String>,
    ) -> Result<CommandAttempt, IntegrationError> {
        let command = self
            .methods(integration_id)
            .into_iter()
            .find_map(|m| match m {
                Method::Command { id, command, .. } if id == method_id => Some(command),
                _ => None,
            })
            .filter(|command| command.first().is_some_and(|c| !c.is_empty()))
            .ok_or_else(|| {
                IntegrationError::Defect(format!(
                    "Command method not found: {integration_id}/{method_id}"
                ))
            })?;
        let scope = CancellationToken::new();
        let attempt_id = oc_schema::id::connection();
        let created = self.now();
        let time = AttemptTime {
            created,
            expires: created + ATTEMPT_LIFETIME_MS,
        };
        self.command_attempts.lock().insert(
            attempt_id.clone(),
            CommandAttemptState::Pending {
                integration_id: integration_id.to_string(),
                label,
                message: None,
                persisting: false,
                scope: scope.clone(),
                time,
            },
        );
        let this = Arc::clone(self);
        let id = attempt_id.clone();
        tokio::spawn(async move {
            let run = this.run_command(&id, &command);
            let result = tokio::select! {
                _ = scope.cancelled() => return,
                result = run => result,
            };
            this.settle_command(&id, result).await;
        });
        Ok(CommandAttempt { attempt_id, time })
    }

    async fn run_command(&self, attempt_id: &str, command: &[String]) -> Result<String, String> {
        use tokio::io::AsyncReadExt;
        let mut child = tokio::process::Command::new(&command[0])
            .args(&command[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let collect = tokio::spawn(async move {
            let mut buffer = Vec::new();
            let _ = stdout.read_to_end(&mut buffer).await;
            buffer
        });
        let mut chunk = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let read = stderr.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                break;
            }
            pending.extend_from_slice(&chunk[..read]);
            // Decode complete UTF-8 prefixes (Stream.decodeText).
            let valid = match std::str::from_utf8(&pending) {
                Ok(_) => pending.len(),
                Err(e) => e.valid_up_to(),
            };
            if valid == 0 {
                continue;
            }
            let text = String::from_utf8_lossy(&pending[..valid]).to_string();
            pending.drain(..valid);
            let mut attempts = self.command_attempts.lock();
            if let Some(CommandAttemptState::Pending { message, .. }) = attempts.get_mut(attempt_id)
            {
                message.get_or_insert_with(String::new).push_str(&text);
            }
        }
        let status = child.wait().await.map_err(|e| e.to_string())?;
        if !status.success() {
            let message = match self.command_attempts.lock().get(attempt_id) {
                Some(CommandAttemptState::Pending { message, .. }) => message.clone(),
                _ => None,
            };
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "null".into());
            return Err(message
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("Authentication command exited {code}")));
        }
        let stdout = collect.await.unwrap_or_default();
        let credential = String::from_utf8_lossy(&stdout).trim().to_string();
        if credential.is_empty() {
            return Err("Authentication command returned no credential".into());
        }
        Ok(credential)
    }

    async fn settle_command(&self, attempt_id: &str, result: Result<String, String>) {
        let now = self.now();
        let claimed = {
            let mut attempts = self.command_attempts.lock();
            let Some(CommandAttemptState::Pending {
                persisting,
                integration_id,
                label,
                scope,
                time,
                ..
            }) = attempts.get_mut(attempt_id)
            else {
                return;
            };
            if *persisting {
                return;
            }
            match &result {
                Ok(_) => {
                    *persisting = true;
                    (integration_id.clone(), label.clone(), scope.clone(), *time)
                }
                Err(message) => {
                    let terminal = Terminal {
                        status: TerminalStatus::Failed,
                        integration_id: integration_id.clone(),
                        message: Some(message.clone()),
                        remove_at: now + TERMINAL_RETENTION_MS,
                        time: *time,
                    };
                    let scope = scope.clone();
                    attempts.insert(
                        attempt_id.to_string(),
                        CommandAttemptState::Terminal(terminal),
                    );
                    scope.cancel();
                    return;
                }
            }
        };
        let (integration_id, label, scope, time) = claimed;
        let mut input = CreateCredential::new(
            &integration_id,
            CredentialValue::key(result.expect("checked above")),
        );
        input.label = label;
        let persistence = self.create_credential(input).await;
        let settled = self.now();
        let terminal = Terminal {
            status: if persistence.is_ok() {
                TerminalStatus::Complete
            } else {
                TerminalStatus::Failed
            },
            integration_id,
            message: persistence.err().map(|e| e.to_string()),
            remove_at: settled + TERMINAL_RETENTION_MS,
            time,
        };
        self.command_attempts.lock().insert(
            attempt_id.to_string(),
            CommandAttemptState::Terminal(terminal),
        );
        scope.cancel();
    }

    /// `command.status`.
    pub fn command_status(
        &self,
        integration_id: &str,
        attempt_id: &str,
    ) -> Result<CommandAttemptStatus, IntegrationError> {
        let attempts = self.command_attempts.lock();
        let not_found = || IntegrationError::AttemptNotFound {
            integration_id: integration_id.into(),
            attempt_id: attempt_id.into(),
        };
        match attempts.get(attempt_id).ok_or_else(not_found)? {
            CommandAttemptState::Pending {
                integration_id: owner,
                message,
                time,
                ..
            } => {
                if owner != integration_id {
                    return Err(not_found());
                }
                Ok(CommandAttemptStatus::Pending {
                    message: message.clone().filter(|m| !m.is_empty()),
                    time: *time,
                })
            }
            CommandAttemptState::Terminal(t) => {
                if t.integration_id != integration_id {
                    return Err(not_found());
                }
                Ok(match t.status {
                    TerminalStatus::Complete => CommandAttemptStatus::Complete { time: t.time },
                    TerminalStatus::Expired => CommandAttemptStatus::Expired { time: t.time },
                    TerminalStatus::Failed => CommandAttemptStatus::Failed {
                        message: t
                            .message
                            .clone()
                            .unwrap_or_else(|| "Authentication failed".into()),
                        time: t.time,
                    },
                })
            }
        }
    }

    /// `command.cancel`.
    pub fn cancel_command(&self, integration_id: &str, attempt_id: &str) {
        let mut attempts = self.command_attempts.lock();
        let scope = match attempts.get(attempt_id) {
            Some(CommandAttemptState::Pending {
                integration_id: owner,
                persisting: false,
                scope,
                ..
            }) if owner == integration_id => scope.clone(),
            _ => return,
        };
        attempts.remove(attempt_id);
        scope.cancel();
    }
}

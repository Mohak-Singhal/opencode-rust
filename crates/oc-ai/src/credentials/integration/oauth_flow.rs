//! [`Integrations`] OAuth attempts: connect, settle, status, completion, cancellation and the scrubber.

use super::attempts::{Attempt, AttemptStatus, AttemptTime};
use super::oauth::{AttemptMode, OAuthCallback};
use super::{
    ATTEMPT_LIFETIME_MS, CommandAttemptState, FlowError, FlowResult, IntegrationError,
    Integrations, OAuthAttempt, OAuthConnect, SCRUB_INTERVAL_MS, TERMINAL_RETENTION_MS, Terminal,
    TerminalStatus,
};
use crate::credentials::store::CreateCredential;
use crate::credentials::{OAuthValue, form};
use std::sync::{Arc, Weak};
use tokio_util::sync::CancellationToken;

impl Integrations {
    /// `oauth.connect`: validates the form, runs `authorize`, records a pending attempt and, in `auto` mode,
    /// starts the callback in the background.
    pub async fn connect_oauth(
        self: &Arc<Self>,
        input: OAuthConnect,
    ) -> Result<Attempt, IntegrationError> {
        let implementation = self
            .implementation(&input.integration_id, &input.method_id)
            .ok_or_else(|| {
                IntegrationError::Defect(format!(
                    "OAuth method not found: {}/{}",
                    input.integration_id, input.method_id
                ))
            })?;
        let answer = input.answer.unwrap_or_default();
        if let Some(invalid) = form::check(implementation.info().form.as_deref(), &answer) {
            return Err(IntegrationError::authorization(invalid));
        }
        let scope = CancellationToken::new();
        let authorization = match implementation.authorize(answer, scope.clone()).await {
            Ok(authorization) => authorization,
            Err(error) => {
                scope.cancel();
                return Err(IntegrationError::authorization(error.message));
            }
        };
        let id = oc_schema::id::connection();
        let created = self.now();
        let time = AttemptTime {
            created,
            expires: authorization
                .expires_at
                .unwrap_or(created + ATTEMPT_LIFETIME_MS),
        };
        let mode = authorization.mode();
        let submit = authorization.submit.filter(|_| mode == AttemptMode::Auto);
        let paste = submit.is_some().then_some(true);
        let (auto, code_callback) = match authorization.callback {
            OAuthCallback::Auto(future) => (Some(future), None),
            OAuthCallback::Code(callback) => (None, Some(callback)),
        };
        self.attempts.lock().insert(
            id.clone(),
            OAuthAttempt::Pending {
                completing: mode == AttemptMode::Auto,
                persisting: false,
                mode,
                code_callback,
                submit,
                integration_id: input.integration_id.clone(),
                method_id: input.method_id.clone(),
                label: input.label,
                scope: scope.clone(),
                time,
            },
        );
        if let Some(future) = auto {
            let this = Arc::clone(self);
            let attempt_id = id.clone();
            tokio::spawn(async move {
                let result = tokio::select! {
                    _ = scope.cancelled() => return,
                    result = future => result,
                };
                let _ = this.settle(&attempt_id, result).await;
            });
        }
        Ok(Attempt {
            attempt_id: id,
            url: authorization.url,
            instructions: authorization.instructions,
            mode,
            paste,
            time,
        })
    }

    /// Settles a pending attempt with the callback's result; on success persists the credential.
    async fn settle(
        &self,
        attempt_id: &str,
        result: FlowResult<OAuthValue>,
    ) -> Result<(), IntegrationError> {
        let now = self.now();
        let claimed = {
            let mut attempts = self.attempts.lock();
            let Some(OAuthAttempt::Pending {
                persisting,
                integration_id,
                method_id,
                label,
                scope,
                time,
                ..
            }) = attempts.get_mut(attempt_id)
            else {
                return Ok(());
            };
            if *persisting {
                return Ok(());
            }
            match &result {
                Ok(_) => {
                    *persisting = true;
                    (
                        integration_id.clone(),
                        method_id.clone(),
                        label.clone(),
                        scope.clone(),
                        *time,
                    )
                }
                Err(error) => {
                    let terminal = Terminal {
                        status: TerminalStatus::Failed,
                        integration_id: integration_id.clone(),
                        message: Some(error.message.clone()),
                        remove_at: now + TERMINAL_RETENTION_MS,
                        time: *time,
                    };
                    let scope = scope.clone();
                    attempts.insert(attempt_id.to_string(), OAuthAttempt::Terminal(terminal));
                    scope.cancel();
                    return Ok(());
                }
            }
        };
        let (integration_id, method_id, label, scope, time) = claimed;
        let value = result.expect("checked above");
        let implementation = self.implementation(&integration_id, &method_id);
        let label = label.or_else(|| implementation.as_ref().and_then(|i| i.label(&value)));
        // A shared sign-in has one account: signing in again replaces it, and
        // its credential is stored under the shared integration.
        let shared = implementation.as_ref().and_then(|i| i.shared_identity());
        let previous: Vec<String> = match &shared {
            Some(shared) => self
                .store
                .list(&shared.integration_id)
                .await
                .map(|rows| rows.into_iter().map(|r| r.id).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let storage_id = shared
            .as_ref()
            .map(|s| s.integration_id.clone())
            .unwrap_or_else(|| integration_id.clone());
        let mut input = CreateCredential::new(&storage_id, value.into_value());
        input.label = label;
        let persistence = self.create_credential(input).await;
        if let Ok(created) = &persistence {
            for id in previous.iter().filter(|id| *id != &created.id) {
                let _ = self.store.remove(id).await;
            }
        }
        let settled = self.now();
        let terminal = Terminal {
            status: if persistence.is_ok() {
                TerminalStatus::Complete
            } else {
                TerminalStatus::Failed
            },
            integration_id,
            message: persistence.as_ref().err().map(ToString::to_string),
            remove_at: settled + TERMINAL_RETENTION_MS,
            time,
        };
        self.attempts
            .lock()
            .insert(attempt_id.to_string(), OAuthAttempt::Terminal(terminal));
        scope.cancel();
        persistence.map(|_| ())
    }

    /// `oauth.status`.
    pub fn oauth_status(
        &self,
        integration_id: &str,
        attempt_id: &str,
    ) -> Result<AttemptStatus, IntegrationError> {
        let attempts = self.attempts.lock();
        let not_found = || IntegrationError::AttemptNotFound {
            integration_id: integration_id.into(),
            attempt_id: attempt_id.into(),
        };
        match attempts.get(attempt_id).ok_or_else(not_found)? {
            OAuthAttempt::Pending {
                integration_id: owner,
                time,
                ..
            } => {
                if owner != integration_id {
                    return Err(not_found());
                }
                Ok(AttemptStatus::Pending { time: *time })
            }
            OAuthAttempt::Terminal(t) => {
                if t.integration_id != integration_id {
                    return Err(not_found());
                }
                Ok(match t.status {
                    TerminalStatus::Complete => AttemptStatus::Complete { time: t.time },
                    TerminalStatus::Expired => AttemptStatus::Expired { time: t.time },
                    TerminalStatus::Failed => AttemptStatus::Failed {
                        message: t
                            .message
                            .clone()
                            .unwrap_or_else(|| "Authorization failed".into()),
                        time: t.time,
                    },
                })
            }
        }
    }

    /// `oauth.complete`: runs a `code`-mode callback and stores its credential. A `code` for an `auto` attempt that
    /// accepts a pasted redirect URL is handed to it; the attempt still settles through its callback, and clients keep
    /// polling its status for the result.
    pub async fn complete_oauth(
        &self,
        integration_id: &str,
        attempt_id: &str,
        code: Option<String>,
    ) -> Result<(), IntegrationError> {
        let callback = {
            let mut attempts = self.attempts.lock();
            let not_found = || IntegrationError::AttemptNotFound {
                integration_id: integration_id.into(),
                attempt_id: attempt_id.into(),
            };
            match attempts.get_mut(attempt_id) {
                None => return Err(not_found()),
                Some(OAuthAttempt::Terminal(t)) => {
                    if t.integration_id != integration_id {
                        return Err(not_found());
                    }
                    return Ok(());
                }
                Some(OAuthAttempt::Pending {
                    integration_id: owner,
                    mode,
                    completing,
                    code_callback,
                    submit,
                    ..
                }) => {
                    if owner != integration_id {
                        return Err(not_found());
                    }
                    if let (AttemptMode::Auto, Some(submit), Some(code)) =
                        (*mode, submit.as_ref(), code.as_ref())
                    {
                        Err(submit(code.clone()))
                    } else {
                        if *mode == AttemptMode::Code && code.is_none() {
                            return Err(IntegrationError::CodeRequired {
                                attempt_id: attempt_id.into(),
                            });
                        }
                        if *completing {
                            return Err(IntegrationError::Defect(format!(
                                "OAuth attempt already completing: {attempt_id}"
                            )));
                        }
                        *completing = true;
                        Ok(code_callback.take())
                    }
                }
            }
        };
        let callback = match callback {
            Ok(callback) => callback,
            Err(pasted) => return pasted.await.map_err(IntegrationError::Authorization),
        };
        let Some(callback) = callback else {
            return Err(IntegrationError::Defect(format!(
                "OAuth attempt already completing: {attempt_id}"
            )));
        };
        let result = callback(code.unwrap_or_default())
            .await
            .map_err(|e| FlowError::new(IntegrationError::authorization(e.message).to_string()));
        let failure = result.as_ref().err().cloned();
        self.settle(attempt_id, result).await?;
        match failure {
            Some(error) => Err(IntegrationError::Authorization(error.message)),
            None => Ok(()),
        }
    }

    /// `oauth.cancel`: removes a pending attempt and closes its scope (stops loopback servers).
    pub fn cancel_oauth(&self, integration_id: &str, attempt_id: &str) {
        let mut attempts = self.attempts.lock();
        let scope = match attempts.get(attempt_id) {
            Some(OAuthAttempt::Pending {
                integration_id: owner,
                persisting: false,
                scope,
                ..
            }) if owner == integration_id => scope.clone(),
            _ => return,
        };
        attempts.remove(attempt_id);
        tracing::info!(
            integrationID = integration_id,
            attemptID = attempt_id,
            reason = "cancelled",
            "integration oauth attempt closed"
        );
        scope.cancel();
    }

    /// Expires pending attempts past their deadline and drops terminal attempts past retention.
    pub fn scrub(&self) {
        let now = self.now();
        let mut attempts = self.attempts.lock();
        let ids: Vec<String> = attempts.keys().cloned().collect();
        for id in ids {
            let expire = match attempts.get(&id) {
                Some(OAuthAttempt::Pending {
                    persisting: false,
                    time,
                    integration_id,
                    scope,
                    ..
                }) if time.expires <= now => Some((integration_id.clone(), *time, scope.clone())),
                Some(OAuthAttempt::Terminal(t)) if t.remove_at <= now => {
                    attempts.remove(&id);
                    None
                }
                _ => None,
            };
            if let Some((integration_id, time, scope)) = expire {
                tracing::info!(integrationID = %integration_id, attemptID = %id, reason = "expired", "integration oauth attempt closed");
                attempts.insert(
                    id,
                    OAuthAttempt::Terminal(Terminal {
                        status: TerminalStatus::Expired,
                        integration_id,
                        message: None,
                        remove_at: now + TERMINAL_RETENTION_MS,
                        time,
                    }),
                );
                scope.cancel();
            }
        }
        drop(attempts);
        let mut commands = self.command_attempts.lock();
        let ids: Vec<String> = commands.keys().cloned().collect();
        for id in ids {
            let expire = match commands.get(&id) {
                Some(CommandAttemptState::Pending {
                    persisting: false,
                    time,
                    integration_id,
                    scope,
                    ..
                }) if time.expires <= now => Some((integration_id.clone(), *time, scope.clone())),
                Some(CommandAttemptState::Terminal(t)) if t.remove_at <= now => {
                    commands.remove(&id);
                    None
                }
                _ => None,
            };
            if let Some((integration_id, time, scope)) = expire {
                commands.insert(
                    id,
                    CommandAttemptState::Terminal(Terminal {
                        status: TerminalStatus::Expired,
                        integration_id,
                        message: None,
                        remove_at: now + TERMINAL_RETENTION_MS,
                        time,
                    }),
                );
                scope.cancel();
            }
        }
    }

    /// Starts the 30 s scrubber; it stops when the service is dropped.
    pub fn spawn_scrubber(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(std::time::Duration::from_millis(SCRUB_INTERVAL_MS));
            interval.tick().await;
            loop {
                interval.tick().await;
                match weak.upgrade() {
                    Some(this) => this.scrub(),
                    None => break,
                }
            }
        })
    }

    // ---- command attempts ------------------------------------------------------------------
}

//! Resumable provider generation jobs (`packages/ai/src/generation.ts`).
//!
//! The token is provider-owned JSON. Keeping it on the generation lets callers persist it and resume a job
//! without retaining the original request object.

use crate::error::AIError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Completed,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Failed,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub id: String,
    pub status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
}

/// Provider-specific polling and result operations. Implementations close over their model/deployment.
#[async_trait]
pub trait GenerationRoute<Response>: Send + Sync {
    async fn status(&self, token: &Value) -> Result<Snapshot, AIError>;
    async fn result(&self, token: &Value) -> Result<Response, AIError>;
    async fn cancel(&self, token: &Value) -> Result<(), AIError> {
        let _ = token;
        Ok(())
    }
}

pub struct Generation<Response> {
    pub route: Arc<dyn GenerationRoute<Response>>,
    pub token: Value,
    pub snapshot: Snapshot,
}

impl<Response> Clone for Generation<Response> {
    fn clone(&self) -> Self {
        Self {
            route: self.route.clone(),
            token: self.token.clone(),
            snapshot: self.snapshot.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PollOptions {
    pub interval: Duration,
    pub timeout: Duration,
}

impl Default for PollOptions {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(5),
            timeout: Duration::from_secs(600),
        }
    }
}

impl<Response> Generation<Response> {
    pub fn new(
        route: Arc<dyn GenerationRoute<Response>>,
        token: Value,
        snapshot: Snapshot,
    ) -> Self {
        Self {
            route,
            token,
            snapshot,
        }
    }

    pub async fn refresh(&self) -> Result<Self, AIError> {
        let snapshot = self.route.status(&self.token).await?;
        Ok(Self::new(self.route.clone(), self.token.clone(), snapshot))
    }

    pub async fn result(&self) -> Result<Response, AIError> {
        self.route.result(&self.token).await
    }
    pub async fn cancel(&self) -> Result<(), AIError> {
        self.route.cancel(&self.token).await
    }

    /// Poll through `running` observations and return the provider result once the job is terminal.
    pub async fn wait(&self, options: PollOptions) -> Result<Response, AIError> {
        let deadline = tokio::time::Instant::now() + options.timeout;
        let mut current = self.clone();
        loop {
            if current.snapshot.status != Status::Running {
                return current.result().await;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(AIError::new(
                    crate::error::ErrorKind::Timeout {
                        timeout_ms: Some(options.timeout.as_millis() as f64),
                    },
                    format!(
                        "Generation {} did not finish before timeout",
                        self.snapshot.id
                    ),
                ));
            }
            tokio::time::sleep(options.interval.min(remaining)).await;
            current = tokio::time::timeout_at(deadline, current.refresh())
                .await
                .map_err(|_| {
                    AIError::new(
                        crate::error::ErrorKind::Timeout {
                            timeout_ms: Some(options.timeout.as_millis() as f64),
                        },
                        format!(
                            "Generation {} did not finish before timeout",
                            self.snapshot.id
                        ),
                    )
                })??;
        }
    }
}

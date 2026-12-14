//! Requests, waits, shutdown, handoff and subscriptions on a `DaemonTransport`.

use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::handoff::Handoff;
use crate::wire::{Exited, Registration, WireResponse};

use super::{
    DaemonAttachment, DaemonError, DaemonTransport, ErrorKind, OwnerCall, POLL, SubscribeInput,
    TIMEOUT, failure, subscribe_raw, wait_raw,
};

impl DaemonTransport {
    /// `request(value, start)`: one framed request with the upstream retry policy.
    pub async fn request(
        &self,
        value: Value,
        should_start: bool,
    ) -> Result<WireResponse, DaemonError> {
        match self.attempt(&value, should_start).await {
            Ok(response) => Ok(response),
            Err(error) if error.kind == ErrorKind::Registration => {
                self.attempt(&value, should_start).await
            }
            Err(error) if error.kind != ErrorKind::Connect => Err(error),
            Err(error) => {
                self.state.lock().registration = None;
                if !should_start {
                    return Err(error);
                }
                self.attempt(&value, true).await
            }
        }
    }

    /// `wait(id)`: waits on its own connection, with no timeout, until the pipe process exits. Never starts the
    /// daemon. Dropping the future closes the connection.
    pub async fn wait(&self, process: u64) -> Result<Exited, DaemonError> {
        match self.wait_attempt(process).await {
            Err(error) if error.kind == ErrorKind::Registration => self.wait_attempt(process).await,
            other => other,
        }
    }

    pub(super) async fn wait_attempt(&self, process: u64) -> Result<Exited, DaemonError> {
        let current = self.connect(false).await?;
        wait_raw(&current, process).await.inspect_err(|error| {
            if error.kind == ErrorKind::Registration {
                self.forget(&current);
            }
        })
    }

    /// `requestIfRunning(value)`: `Ok(None)` when no daemon is reachable.
    pub async fn request_if_running(
        &self,
        value: Value,
    ) -> Result<Option<WireResponse>, DaemonError> {
        match self.request(value, false).await {
            Ok(response) => Ok(Some(response)),
            Err(error) if error.kind == ErrorKind::Connect => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `shutdown`: ask the daemon to stop and wait (≤ 5 s) until it is gone.
    pub async fn shutdown(&self) -> Result<Option<WireResponse>, DaemonError> {
        let response = self.request_if_running(json!({ "op": "shutdown" })).await?;
        self.state.lock().registration = None;
        let Some(response) = response else {
            return Ok(None);
        };
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if self.discover(None).await.is_err() {
                return Ok(Some(response));
            }
            tokio::time::sleep(POLL).await;
        }
        Err(DaemonError::new(
            ErrorKind::Connect,
            "opencode-pty did not stop",
        ))
    }

    /// `handoff`: `prepare_handoff` over the owner connection. `Ok(None)` when not owning a daemon.
    pub async fn handoff(&self) -> Result<Option<Handoff>, DaemonError> {
        let _permit = self.startup.lock().await;
        let (tx, registered, id) = {
            let state = self.state.lock();
            match (&state.owner, &state.registration) {
                (Some(owner), Some(registration)) => {
                    (owner.tx.clone(), registration.clone(), state.id.clone())
                }
                _ => return Ok(None),
            }
        };
        let (reply, receive) = oneshot::channel();
        let closed = || {
            DaemonError::new(
                ErrorKind::Response,
                "PTY daemon closed its ownership connection",
            )
        };
        tx.send(OwnerCall {
            request: json!({ "op": "prepare_handoff" }),
            reply,
        })
        .await
        .map_err(|_| closed())?;
        let response = receive
            .await
            .map_err(|_| closed())?
            .map_err(failure(ErrorKind::Response))?;
        let WireResponse::Handoff { ticket, expires_at } = response else {
            return Err(DaemonError::new(
                ErrorKind::Protocol,
                "Expected PTY handoff ticket",
            ));
        };
        Ok(Some(Handoff {
            directory: self.root.join(id).to_string_lossy().into_owned(),
            instance_id: registered.instance_id,
            ticket,
            expires_at: expires_at as i64,
        }))
    }

    /// `subscribe(id, input)`.
    pub async fn subscribe(
        &self,
        terminal: u64,
        input: &SubscribeInput,
    ) -> Result<DaemonAttachment, DaemonError> {
        match self.subscribe_attempt(terminal, input).await {
            Err(error) if error.kind == ErrorKind::Registration => {
                self.subscribe_attempt(terminal, input).await
            }
            other => other,
        }
    }

    pub(super) async fn subscribe_attempt(
        &self,
        terminal: u64,
        input: &SubscribeInput,
    ) -> Result<DaemonAttachment, DaemonError> {
        let current = self.connect(false).await?;
        subscribe_raw(&current, terminal, input)
            .await
            .inspect_err(|error| {
                if error.kind == ErrorKind::Registration {
                    self.forget(&current);
                }
            })
    }
}

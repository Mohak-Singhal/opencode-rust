//! Starting, claiming and connecting to the daemon: adoption, discovery and spawn.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::handoff::Handoff;
use crate::wire::{Registration, WireResponse};

use super::{
    DaemonError, DaemonTransport, ErrorKind, Owner, POLL, TIMEOUT, discover_in, failure, now_ms,
    one_shot, open_owner, owner_actor, terminate,
};

impl DaemonTransport {
    pub(super) async fn adopt(&self, inherited: Handoff) {
        let mut found: Option<Registration> = None;
        let result: Result<(), DaemonError> = async {
            if (inherited.expires_at as i128) <= now_ms() as i128 {
                return Err(DaemonError::new(
                    ErrorKind::Registration,
                    "PTY restart handoff expired",
                ));
            }
            let directory = PathBuf::from(&inherited.directory);
            let id = directory
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.state.lock().id = id.clone();
            let registration = self.discover(Some(&directory)).await?;
            found = Some(registration.clone());
            if registration.instance_id != inherited.instance_id {
                return Err(DaemonError::new(
                    ErrorKind::Registration,
                    "PTY restart daemon changed",
                ));
            }
            self.claim(&registration, Some(&inherited.ticket)).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(cause = %error.message, "Discarding PTY restart handoff; persistent terminals will start fresh");
            if let Some(found) = found {
                let _ = one_shot(&found, json!({ "op": "shutdown" })).await;
            }
            self.abandon();
        }
    }

    pub(super) async fn claim(
        &self,
        current: &Registration,
        ticket: Option<&str>,
    ) -> Result<(), DaemonError> {
        let opened = tokio::time::timeout(TIMEOUT, open_owner(current, ticket))
            .await
            .map_err(|_| DaemonError::new(ErrorKind::Connect, "PTY ownership claim timed out"))?
            .map_err(failure(ErrorKind::Connect))?;
        let (reader, writer) = opened;
        let mut state = self.state.lock();
        if state.closed {
            return Err(DaemonError::new(
                ErrorKind::Connect,
                "PTY owner scope is closed",
            ));
        }
        state.seq += 1;
        let seq = state.seq;
        let (tx, rx) = mpsc::channel(4);
        state.owner = Some(Owner { seq, tx });
        state.registration = Some(current.clone());
        tokio::spawn(owner_actor(
            Arc::downgrade(&self.state),
            seq,
            current.token.clone(),
            reader,
            writer,
            rx,
        ));
        Ok(())
    }

    /// `discover(directory = <root>/<id>)`.
    pub async fn discover(&self, directory: Option<&Path>) -> Result<Registration, DaemonError> {
        let directory = directory
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.directory());
        discover_in(&directory).await
    }

    pub(super) async fn spawn_daemon(&self) -> Result<Registration, DaemonError> {
        let executable = (self.binary)().await.map_err(failure(ErrorKind::Spawn))?;
        let id = self.id();
        let mut command = tokio::process::Command::new(&executable);
        command
            .arg("daemon")
            .arg("--runtime-dir")
            .arg(&self.root)
            .arg("--name")
            .arg(&id)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        // SAFETY: setsid is async-signal-safe; this mirrors Node's `detached: true`.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        // Node's `detached: true, windowsHide: true`: its own process group, no console window.
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        let mut child = command
            .spawn()
            .map_err(|e| DaemonError::new(ErrorKind::Spawn, e.to_string()))?;
        let pid = child.id().map(u64::from);
        let result = async {
            let deadline = Instant::now() + TIMEOUT;
            let mut last: Option<DaemonError> = None;
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                match self.discover(None).await {
                    Ok(found) => {
                        self.claim(&found, None).await?;
                        return Ok(found);
                    }
                    // The binary we just started speaks another protocol: waiting longer cannot help.
                    Err(error)
                        if error.kind == ErrorKind::Protocol
                            && error.pid.is_some()
                            && error.pid == pid =>
                    {
                        self.state.lock().incompatible = Some(error.clone());
                        return Err(error);
                    }
                    Err(error) => last = Some(error),
                }
                tokio::time::sleep(POLL).await;
            }
            Err(last.unwrap_or_else(|| {
                DaemonError::new(ErrorKind::Connect, "opencode-pty did not become ready")
            }))
        }
        .await;
        if result.is_err() {
            terminate(&mut child);
        }
        result
    }

    /// An unreachable daemon, or one left by another release, can still hold this directory's lock, so retry once in
    /// a fresh directory. A binary that cannot be spawned, or that speaks another protocol, fails the same way again.
    pub(super) async fn start(&self) -> Result<Registration, DaemonError> {
        match self.spawn_daemon().await {
            Ok(found) => Ok(found),
            Err(error)
                if error.kind == ErrorKind::Spawn
                    || self.state.lock().incompatible.as_ref() == Some(&error) =>
            {
                Err(error)
            }
            Err(error) => {
                tracing::warn!(cause = %error.message, "Starting opencode-pty in a fresh runtime directory");
                self.abandon();
                self.spawn_daemon().await
            }
        }
    }

    pub(super) fn abandon(&self) {
        let mut state = self.state.lock();
        state.owner = None;
        state.registration = None;
        state.id = uuid::Uuid::new_v4().to_string();
    }

    pub(super) async fn connect(&self, should_start: bool) -> Result<Registration, DaemonError> {
        {
            let state = self.state.lock();
            if state.closed {
                return Err(DaemonError::new(
                    ErrorKind::Connect,
                    "PTY owner scope is closed",
                ));
            }
            if let Some(registration) = &state.registration {
                return Ok(registration.clone());
            }
        }
        let _permit = self.startup.lock().await;
        if let Some(registration) = &self.state.lock().registration {
            return Ok(registration.clone());
        }
        let found = match self.discover(None).await {
            Ok(found) => found,
            Err(error) if should_start && error.kind == ErrorKind::Connect => {
                // Starting the same incompatible binary again would only fail again.
                let incompatible = self.state.lock().incompatible.clone();
                match incompatible {
                    Some(error) => return Err(error),
                    None => self.start().await?,
                }
            }
            Err(error) => return Err(error),
        };
        let owned = self.state.lock().owner.is_some();
        if !owned {
            self.claim(&found, None).await?;
        }
        self.state.lock().registration = Some(found.clone());
        Ok(found)
    }

    pub(super) fn forget(&self, current: &Registration) {
        let mut state = self.state.lock();
        if state.registration.as_ref() == Some(current) {
            state.registration = None;
        }
    }

    pub(super) async fn attempt(
        &self,
        value: &Value,
        should_start: bool,
    ) -> Result<WireResponse, DaemonError> {
        let current = self.connect(should_start).await?;
        one_shot(&current, value.clone())
            .await
            .inspect_err(|error| {
                if error.kind == ErrorKind::Registration {
                    self.forget(&current);
                }
            })
    }
}

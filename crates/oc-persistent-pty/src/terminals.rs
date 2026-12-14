//! Terminal registry operations: list, create, rename, remove, shutdown and handoff.

use super::*;

impl PersistentPty {
    /// `list(sessionID?)`: `[]` when no daemon is running.
    pub async fn list(&self, session_id: Option<&str>) -> Result<Vec<Info>> {
        let Some(response) = self
            .inner
            .daemon
            .request_if_running(json!({ "op": "list", "mode": "pty" }))
            .await?
        else {
            return Ok(Vec::new());
        };
        let wire::WireResponse::Processes { processes } = &response else {
            return Err(unexpected(&response));
        };
        Ok(processes
            .iter()
            .map(Info::from_wire)
            .filter(|t| session_id.is_none_or(|s| t.session_id == s))
            .collect())
    }

    /// `get(id)`. Any ID that is not one of ours names no terminal; every other method looks the terminal up here
    /// first.
    pub async fn get(&self, id: &str) -> Result<Info> {
        let found = match parse_id(id) {
            Some(parsed) => self
                .lookup(parsed)
                .await
                .map_err(|error| Error::Unavailable(error.message))?,
            None => None,
        };
        match found {
            Some(process) if process.mode == wire::Mode::Pty => Ok(Info::from_wire(&process)),
            _ => Err(Error::NotFound(id.to_string())),
        }
    }

    /// `lookup`: `get` fails only for an unknown id, and no running daemon has no processes.
    pub(super) async fn lookup(
        &self,
        id: u64,
    ) -> std::result::Result<Option<ProcessInfo>, DaemonError> {
        match self
            .inner
            .daemon
            .request_if_running(json!({ "op": "get", "id": id }))
            .await
        {
            Ok(None) => Ok(None),
            Ok(Some(wire::WireResponse::Process { process })) => Ok(Some(process)),
            Ok(Some(other)) => Err(DaemonError::new(
                ErrorKind::Response,
                format!("unexpected opencode-pty response: {}", other.type_name()),
            )),
            Err(error) if error.kind == ErrorKind::Request => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn wire_id(id: &str) -> Result<u64> {
        from_id(id).map_err(Error::Unavailable)
    }

    /// `create(sessionID, input)`: spawns the daemon on first use; publishes `persistent-pty.added`.
    pub async fn create(&self, session_id: &str, input: CreateInput) -> Result<Info> {
        // Checked before any daemon request, so a bad cwd never spawns the daemon.
        let cwd = resolve_path(input.cwd.as_deref().unwrap_or("/"));
        if !tokio::fs::metadata(&cwd)
            .await
            .is_ok_and(|info| info.is_dir())
        {
            return Err(Error::InvalidCwd {
                message: format!("cwd is not a directory: {cwd}"),
                cwd,
            });
        }
        let program = input
            .command
            .clone()
            .unwrap_or_else(|| (self.inner.shell)());
        let response = self
            .request(
                json!({
                    "op": "create_pty",
                    "program": program,
                    "args": input.args,
                    "cwd": cwd,
                    "title": input.title,
                    "group_id": session_id,
                    "env": input.env,
                    "cols": input.size.map(|s| s.cols).unwrap_or(80),
                    "rows": input.size.map(|s| s.rows).unwrap_or(24),
                }),
                true,
            )
            .await?;
        let wire::WireResponse::Created { process } = &response else {
            return Err(unexpected(&response));
        };
        let terminal = Info::from_wire(process);
        self.publish(BusEvent::Added {
            session_id: session_id.to_string(),
            terminal: terminal.clone(),
        });
        Ok(terminal)
    }

    pub(super) fn expect_ok(response: wire::WireResponse) -> Result<()> {
        if response == wire::WireResponse::Ok {
            Ok(())
        } else {
            Err(unexpected(&response))
        }
    }

    /// `remove(id)`: `terminate`; publishes `persistent-pty.removed`.
    pub async fn remove(&self, id: &str) -> Result<()> {
        let terminal = self.get(id).await?;
        let response = self
            .request(
                json!({ "op": "terminate", "id": Self::wire_id(id)? }),
                false,
            )
            .await?;
        Self::expect_ok(response)?;
        {
            let mut current = self.inner.current.lock();
            if current.get(&terminal.session_id).map(String::as_str) == Some(id) {
                current.remove(&terminal.session_id);
            }
        }
        self.publish(BusEvent::Removed {
            session_id: terminal.session_id,
            pty_id: id.to_string(),
        });
        Ok(())
    }

    /// `rename(id, title)`: sets (or with `None` clears) the user title; publishes `persistent-pty.updated`.
    pub async fn rename(&self, id: &str, title: Option<&str>) -> Result<Info> {
        let terminal = self.get(id).await?;
        let response = self
            .request(
                json!({ "op": "rename", "id": Self::wire_id(id)?, "title": title }),
                false,
            )
            .await?;
        Self::expect_ok(response)?;
        let renamed = self.get(id).await?;
        self.publish(BusEvent::Updated {
            session_id: terminal.session_id,
            terminal: renamed.clone(),
        });
        Ok(renamed)
    }

    /// `removeSession(sessionID)` (run on each `session.deleted`): removes the session's terminals. A terminal
    /// already gone is skipped and an unavailable daemon is only logged, so one failure never ends the cleanup.
    pub async fn remove_session(&self, session_id: &str) {
        match self.list(Some(session_id)).await {
            Ok(terminals) => {
                for terminal in terminals {
                    match self.remove(&terminal.id).await {
                        Ok(()) | Err(Error::NotFound(_)) => {}
                        Err(error) => tracing::warn!(
                            sessionID = %session_id,
                            id = %terminal.id,
                            error = %error,
                            "failed to remove deleted session's terminal"
                        ),
                    }
                }
            }
            Err(error) => {
                tracing::warn!(sessionID = %session_id, error = %error, "failed to list deleted session's terminals")
            }
        }
        self.inner.current.lock().remove(session_id);
    }

    /// `shutdown()`: stop the daemon and all terminals (explicit restart/stop/uninstall).
    pub async fn shutdown(&self) -> Result<()> {
        self.inner.handoff_expires_at.store(0, Ordering::SeqCst);
        let response = self.inner.daemon.shutdown().await?;
        self.inner.current.lock().clear();
        match response {
            None => Ok(()),
            Some(response) => Self::expect_ok(response),
        }
    }

    /// `handoff()`: prepare a restart handoff; `None` when no daemon is owned.
    pub async fn handoff(&self) -> Result<Option<Handoff>> {
        let prepared = self.inner.daemon.handoff().await?;
        if let Some(handoff) = &prepared {
            self.inner
                .handoff_expires_at
                .store(handoff.expires_at, Ordering::SeqCst);
        }
        Ok(prepared)
    }

    /// `handoffPrepared()`: whether a handoff to the next server is prepared and its ticket still valid. This
    /// server is being replaced, so the daemon's processes should be left running for the next one. A shutdown
    /// clears it.
    pub fn handoff_prepared(&self) -> bool {
        daemon::now_ms() < self.inner.handoff_expires_at.load(Ordering::SeqCst)
    }
}

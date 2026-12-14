//! `EnvironmentDriver` for `MachineDriver`: the environment operations forwarded to the connected machine.

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot};

use super::{MachineDriver, MachineError, ProcessTrack, START_GRACE};
use crate::environment::{
    DirEntry, DriverOptions, EnvironmentDriver, EnvironmentError, FileInfo, ReadRange, SpawnOutput,
    SpawnSpec,
};
use crate::machine::wire;
use crate::machine::wire::{FileCallOp, MAX_STDIN_CHUNK_SIZE, ReadResult, ToWorker};

#[async_trait]
impl EnvironmentDriver for MachineDriver {
    fn options(&self) -> DriverOptions {
        DriverOptions {
            path: Some("posix".to_string()),
            shell: Some("sh".to_string()),
            home: self.hello().map(|h| h.home),
        }
    }

    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        if spec.argv.is_empty() {
            return Err(EnvironmentError::SpawnFailed {
                message: "argv must not be empty".to_string(),
            });
        }
        if spec.cwd.is_empty() {
            return Err(EnvironmentError::SpawnFailed {
                message: format!(
                    "a command without a working directory is not supported on {}",
                    self.id()
                ),
            });
        }

        let process_id = uuid::Uuid::new_v4().to_string();
        let (started_tx, mut started_rx) = oneshot::channel();
        let (exited_tx, exited_rx) = oneshot::channel();
        let (stdout_tx, mut stdout_rx) = mpsc::unbounded_channel();
        let (stderr_tx, mut stderr_rx) = mpsc::unbounded_channel();

        let (current, mut lost_rx) = {
            let mut st = self.state.lock();
            let Some(current) = st.link.clone() else {
                return Err(EnvironmentError::SpawnFailed {
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            };
            st.processes.insert(
                process_id.clone(),
                ProcessTrack {
                    started: Some(started_tx),
                    stdout_tx,
                    stderr_tx,
                    exited: Some(exited_tx),
                    delivered: 0,
                    is_started: false,
                },
            );
            let start_msg = ToWorker::Start {
                id: process_id.clone(),
                argv: spec.argv,
                cwd: spec.cwd,
                env: spec.env,
                stdin: spec.stdin.is_some(),
            };
            if current.send.send(start_msg).is_err() {
                st.processes.remove(&process_id);
                return Err(EnvironmentError::SpawnFailed {
                    message: MachineError::NotSent {
                        machine: st.id.clone(),
                    }
                    .to_string(),
                });
            }
            let lost_rx = current.lost_tx.subscribe();
            (current, lost_rx)
        };
        drop(current);

        // Wait for `started`, with START_GRACE if the link is lost mid-handshake.
        let pid_res = tokio::select! {
            res = &mut started_rx => res.map_err(|_| "start cancelled".to_string()).and_then(|r| r),
            _ = lost_rx.changed() => {
                tokio::select! {
                    res = &mut started_rx => res.map_err(|_| "start cancelled".to_string()).and_then(|r| r),
                    _ = tokio::time::sleep(START_GRACE) => {
                        let msg = MachineError::Unknown { machine: self.id() }.to_string();
                        self.state.lock().fail_process(&process_id, &msg);
                        Err(msg)
                    }
                }
            }
        };

        if let Err(message) = pid_res {
            self.state.lock().fail_process(&process_id, &message);
            return Err(EnvironmentError::SpawnFailed { message });
        }

        if let Some(stdin_bytes) = spec.stdin {
            for chunk in stdin_bytes.chunks(MAX_STDIN_CHUNK_SIZE) {
                if let Err(err) = self
                    .send_stdin_chunk(&process_id, Some(chunk.to_vec()))
                    .await
                {
                    self.kill_process(&process_id, "SIGTERM");
                    self.state.lock().fail_process(&process_id, &err);
                    return Err(EnvironmentError::SpawnFailed { message: err });
                }
            }
            if let Err(err) = self.send_stdin_chunk(&process_id, None).await {
                self.kill_process(&process_id, "SIGTERM");
                self.state.lock().fail_process(&process_id, &err);
                return Err(EnvironmentError::SpawnFailed { message: err });
            }
        }

        let (code, signal) = exited_rx
            .await
            .map_err(|_| EnvironmentError::SpawnFailed {
                message: MachineError::Unknown { machine: self.id() }.to_string(),
            })?
            .map_err(|message| EnvironmentError::SpawnFailed { message })?;

        let mut stdout = Vec::new();
        while let Ok(chunk) = stdout_rx.try_recv() {
            stdout.extend_from_slice(&chunk);
        }
        let mut stderr = Vec::new();
        while let Ok(chunk) = stderr_rx.try_recv() {
            stderr.extend_from_slice(&chunk);
        }

        Ok(SpawnOutput {
            code,
            signal,
            stdout,
            stderr,
        })
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Read {
                    path: path.to_string(),
                    range,
                },
            )
            .await?;
        let parsed: ReadResult =
            wire::decode_fs_result(path, "file", reply.ok, reply.result, reply.error)?;
        Ok((parsed.info, parsed.bytes))
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Write {
                    path: path.to_string(),
                    bytes: bytes.to_vec(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Append {
                    path: path.to_string(),
                    bytes: bytes.to_vec(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Stat {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_stat(path, reply.ok, reply.result, reply.error)
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::List {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_list(path, reply.ok, reply.result, reply.error)
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Remove {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                from,
                FileCallOp::Move {
                    from: from.to_string(),
                    to: to.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(from, reply.ok, reply.error)
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        let reply = self
            .fs_call(
                path,
                FileCallOp::Mkdir {
                    path: path.to_string(),
                },
            )
            .await?;
        wire::decode_fs_unit(path, reply.ok, reply.error)
    }
}

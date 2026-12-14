//! Machine file read/list and machine add/list/remove at the backend level (matrix rows:
//! "Machine file read authorises…", "Machine file list resolves symlinks…", and the
//! "Machine pairing, link, add/list/remove" row's server side).
//!
//! The workspace path form (`wrk_…:/abs/path`) is driven with a fake workspace driver whose
//! environment is the local filesystem, so `locate` + the real backend ops run end to end.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use oc_backend::Engine;
use oc_core::environment::{
    DirEntry, EnvironmentDriver, EnvironmentError, FileInfo, FileType, ReadRange, SpawnOutput,
    SpawnSpec,
};
use oc_core::workspace::{SaveBindingFn, WorkspaceDriver, WorkspaceError};
use oc_server::ExperimentalBackend as _;
use oc_server::RequestContext;
use oc_server::generated::{
    ExperimentalMachineAddRequest, ExperimentalMachineFileListRequest,
    ExperimentalMachineFileReadRequest, ExperimentalMachineListRequest,
    ExperimentalMachineRemoveRequest, MachineAddPayload, MachineInviteReachItem, MachineReach,
};

// ---- a local-filesystem environment driver (test-only) ----

fn info_of(path: &str) -> Result<FileInfo, EnvironmentError> {
    let meta = std::fs::metadata(path).map_err(|_| EnvironmentError::NotFound {
        path: path.to_string(),
    })?;
    let kind = if meta.is_dir() {
        FileType::Directory
    } else if meta.is_file() {
        FileType::File
    } else {
        FileType::Other
    };
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0);
    Ok(FileInfo {
        kind,
        size: meta.len(),
        mtime_ms,
    })
}

struct LocalFsDriver;

#[async_trait]
impl EnvironmentDriver for LocalFsDriver {
    async fn spawn(&self, _spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        Err(EnvironmentError::SpawnFailed {
            message: "spawn is not supported by the test driver".into(),
        })
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        let info = info_of(path)?;
        if info.kind == FileType::Directory {
            return Err(EnvironmentError::WrongKind {
                path: path.to_string(),
                expected: "file",
                actual: info.kind,
            });
        }
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|_| EnvironmentError::NotFound {
                path: path.to_string(),
            })?;
        let slice = match range {
            Some(r) => {
                let start = (r.offset as usize).min(bytes.len());
                let end = (start + r.length as usize).min(bytes.len());
                bytes[start..end].to_vec()
            }
            None => bytes,
        };
        Ok((info, slice))
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        tokio::fs::write(path, bytes)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        use tokio::io::AsyncWriteExt as _;
        let mut f = tokio::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })?;
        f.write_all(bytes)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        info_of(path)
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        let mut read = tokio::fs::read_dir(path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                EnvironmentError::NotFound {
                    path: path.to_string(),
                }
            } else {
                EnvironmentError::Failed {
                    path: path.to_string(),
                    message: e.to_string(),
                }
            }
        })?;
        let mut out = Vec::new();
        while let Some(entry) = read
            .next_entry()
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })?
        {
            let ft = entry
                .file_type()
                .await
                .map_err(|e| EnvironmentError::Failed {
                    path: entry.path().display().to_string(),
                    message: e.to_string(),
                })?;
            let kind = if ft.is_symlink() {
                FileType::Symlink
            } else if ft.is_dir() {
                FileType::Directory
            } else if ft.is_file() {
                FileType::File
            } else {
                FileType::Other
            };
            out.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                kind,
            });
        }
        Ok(out)
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        let meta =
            tokio::fs::symlink_metadata(path)
                .await
                .map_err(|_| EnvironmentError::NotFound {
                    path: path.to_string(),
                })?;
        let result = if meta.is_dir() {
            tokio::fs::remove_dir(path).await
        } else {
            tokio::fs::remove_file(path).await
        };
        result.map_err(|e| EnvironmentError::Failed {
            path: path.to_string(),
            message: e.to_string(),
        })
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        tokio::fs::rename(from, to)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: from.to_string(),
                message: e.to_string(),
            })
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        tokio::fs::create_dir_all(path)
            .await
            .map_err(|e| EnvironmentError::Failed {
                path: path.to_string(),
                message: e.to_string(),
            })
    }
}

/// Changes the target between the backend's one-byte metadata probe and its full read.
struct RacingDriver {
    reads: AtomicUsize,
}

#[async_trait]
impl EnvironmentDriver for RacingDriver {
    async fn spawn(&self, spec: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        LocalFsDriver.spawn(spec).await
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        if self.reads.fetch_add(1, Ordering::SeqCst) == 1 {
            tokio::fs::write(path, b"changed while reading")
                .await
                .map_err(|error| EnvironmentError::Failed {
                    path: path.to_string(),
                    message: error.to_string(),
                })?;
        }
        LocalFsDriver.read(path, range).await
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        LocalFsDriver.write(path, bytes).await
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        LocalFsDriver.append(path, bytes).await
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        LocalFsDriver.stat(path).await
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        LocalFsDriver.list(path).await
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        LocalFsDriver.remove(path).await
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        LocalFsDriver.move_file(from, to).await
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        LocalFsDriver.mkdir(path).await
    }
}

struct LocalWorkspaceDriver {
    environment: Arc<dyn EnvironmentDriver>,
}

#[async_trait]
impl WorkspaceDriver for LocalWorkspaceDriver {
    fn provider(&self) -> &str {
        "testlocal"
    }

    async fn create(&self, _workspace_id: &str) -> Result<serde_json::Value, WorkspaceError> {
        Ok(serde_json::json!({}))
    }

    async fn connect(
        &self,
        _workspace_id: &str,
        _binding: serde_json::Value,
        _save_binding: SaveBindingFn,
    ) -> Result<Arc<dyn EnvironmentDriver>, WorkspaceError> {
        Ok(self.environment.clone())
    }

    async fn suspend_for_idle(
        &self,
        _workspace_id: &str,
        _binding: serde_json::Value,
        _save_binding: SaveBindingFn,
    ) -> Result<(), WorkspaceError> {
        Ok(())
    }

    async fn destroy(
        &self,
        _workspace_id: &str,
        _binding: Option<serde_json::Value>,
    ) -> Result<(), WorkspaceError> {
        Ok(())
    }
}

// ---- harness ----

struct Fixture {
    _root: tempfile::TempDir,
    engine: Arc<Engine>,
    workspace: String,
    dir: std::path::PathBuf,
    config: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    fixture_with_environment(Arc::new(LocalFsDriver)).await
}

async fn fixture_with_environment(environment: Arc<dyn EnvironmentDriver>) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| {
        let p = root.path().join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let dir = path("wsroot");
    std::fs::write(dir.join("hello.txt"), b"hello machine").unwrap();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub").join("inner.txt"), b"inner").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("hello.txt"), dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing.txt"), dir.join("broken.txt")).unwrap();
    }
    let config = path("config");
    let global = oc_util::Global {
        home: path("home"),
        data: path("data"),
        cache: path("cache"),
        config: config.clone(),
        state: path("state"),
        tmp: path("tmp"),
        bin: path("bin"),
        log: path("log"),
        repos: path("repos"),
    };
    let app = oc_core::app::App::new(global, oc_storage::Database::memory().unwrap(), "test");
    app.workspace_drivers
        .register(Arc::new(LocalWorkspaceDriver { environment }));
    let workspace = app.workspaces.create("testlocal", None).await.unwrap();
    let engine = Engine::new(app);
    Fixture {
        _root: root,
        engine,
        workspace,
        dir,
        config,
    }
}

fn ctx() -> RequestContext {
    RequestContext::for_test("/tmp")
}

fn ws_path(fx: &Fixture, suffix: &str) -> String {
    format!("{}:{}{suffix}", fx.workspace, fx.dir.display())
}

/// Machine file ops are gated on `experimental.machines` in the base config location
/// (upstream `parse` → `requireEnabled`), so file tests enable it there up front.
fn enable_machines(fx: &Fixture) {
    std::fs::write(
        fx.config.join("opencode.json"),
        r#"{"experimental":{"machines":true}}"#,
    )
    .unwrap();
}

#[tokio::test]
async fn machine_file_read_serves_workspace_bytes_and_rejects_bad_paths() {
    let fx = fixture().await;
    enable_machines(&fx);

    let file = fx
        .engine
        .experimental_machine_file_read(
            &ctx(),
            ExperimentalMachineFileReadRequest {
                path: ws_path(&fx, "/hello.txt"),
                ticket: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(&file.bytes[..], b"hello machine");
    assert_eq!(file.name, "hello.txt");
    assert_eq!(file.mime, "text/plain");
    assert!(file.mtime_ms.is_some_and(|m| m > 0));

    // A symlink reads its target's bytes.
    #[cfg(unix)]
    {
        let linked = fx
            .engine
            .experimental_machine_file_read(
                &ctx(),
                ExperimentalMachineFileReadRequest {
                    path: ws_path(&fx, "/link.txt"),
                    ticket: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(&linked.bytes[..], b"hello machine");
    }

    // Missing file, dangling symlink, relative path, and unknown workspace all error.
    for bad in [
        ws_path(&fx, "/nope.txt"),
        ws_path(&fx, "/broken.txt"),
        format!("{}:relative/hello.txt", fx.workspace),
        "wrk_00000000000000000000000000dead:/tmp/x".to_string(),
        "not-a-machine-path".to_string(),
    ] {
        let err = fx
            .engine
            .experimental_machine_file_read(
                &ctx(),
                ExperimentalMachineFileReadRequest {
                    path: bad.clone(),
                    ticket: None,
                },
            )
            .await;
        assert!(err.is_err(), "expected error for {bad}");
    }
    let _ = Path::new(""); // silence unused-import style lints on some targets
}

#[tokio::test]
async fn machine_file_read_rejects_a_file_changed_between_probe_and_full_read() {
    let fx = fixture_with_environment(Arc::new(RacingDriver {
        reads: AtomicUsize::new(0),
    }))
    .await;
    enable_machines(&fx);
    let error = fx
        .engine
        .experimental_machine_file_read(
            &ctx(),
            ExperimentalMachineFileReadRequest {
                path: ws_path(&fx, "/hello.txt"),
                ticket: None,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("changed while it was read"));
}

#[tokio::test]
async fn machine_file_list_resolves_symlinks_skips_dangling_and_sorts_dirs_first() {
    let fx = fixture().await;
    enable_machines(&fx);
    let entries = fx
        .engine
        .experimental_machine_file_list(
            &ctx(),
            ExperimentalMachineFileListRequest {
                path: ws_path(&fx, ""),
            },
        )
        .await
        .unwrap();

    let describe: Vec<(String, &'static str)> = entries
        .iter()
        .map(|e| {
            (
                e.path.rsplit('/').next().unwrap().to_string(),
                e.r#type.as_str(),
            )
        })
        .collect();
    // Directories first, then files by path; the dangling symlink is left out entirely,
    // and the good symlink resolves to the file it points at.
    assert_eq!(
        describe,
        vec![
            ("sub".to_string(), "directory"),
            ("hello.txt".to_string(), "file"),
            #[cfg(unix)]
            ("link.txt".to_string(), "file"),
        ]
    );
    assert!(
        entries
            .iter()
            .all(|e| e.path.starts_with(&format!("{}:", fx.workspace))),
        "{entries:?}"
    );
}

#[tokio::test]
async fn machines_stay_disabled_when_only_the_request_location_enables_them() {
    let fx = fixture().await;
    // Enabling `experimental.machines` in the request location's own config does not turn machines
    // on: upstream reads the flag from the base configuration location (`global.config`) only.
    std::fs::write(
        fx.dir.join("opencode.json"),
        r#"{"experimental":{"machines":true}}"#,
    )
    .unwrap();
    let ctx = RequestContext::for_test(&fx.dir.display().to_string());
    let error = fx
        .engine
        .experimental_machine_list(&ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap_err();
    assert_eq!(error.status(), 403, "{error}");
    assert!(
        error.to_string().contains("Machines are disabled"),
        "{error}"
    );
    // File ops gate before path validation too (upstream `parse`): a bad path still gets the
    // 403, not a 400 — pinned by the differential machine-file-list/read cases.
    let error = fx
        .engine
        .experimental_machine_file_list(
            &ctx,
            ExperimentalMachineFileListRequest {
                path: "/tmp".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.status(), 403, "{error}");
    assert!(
        error.to_string().contains("Machines are disabled"),
        "{error}"
    );
}

#[tokio::test]
async fn machine_add_list_remove_round_trip_at_the_backend() {
    let fx = fixture().await;
    // Machine ops are gated behind `experimental.machines` in the server's *base* configuration
    // (upstream `baseConfigMachinesEnabled` reads the location at the global config directory):
    // enable it there, not in the request location's config.
    std::fs::write(
        fx.config.join("opencode.json"),
        r#"{"experimental":{"machines":true}}"#,
    )
    .unwrap();
    let ctx = RequestContext::for_test(&fx.dir.display().to_string());
    let ctx = &ctx;

    let invite = fx
        .engine
        .experimental_machine_add(
            ctx,
            ExperimentalMachineAddRequest {
                body: MachineAddPayload {
                    name: "alpha".into(),
                    reach: vec![MachineReach {
                        r#type: Default::default(),
                        url: "ws://127.0.0.1:4096/api/experimental/machine/link".into(),
                    }],
                    replace: None,
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(invite.name, "alpha");
    assert!(!invite.join.is_empty(), "invite carries a join string");
    // Upstream: explicit URLs come first, with Iroh appended when the home endpoint binds
    // (`handlers/machine.ts` add). Whether the endpoint binds is environment-dependent, so the
    // Iroh item is present only on hosts where binding succeeded.
    assert!(
        matches!(
            invite.reach.first(),
            Some(MachineInviteReachItem::MachineReach(_))
        ),
        "explicit URL reach comes first: {:?}",
        invite.reach
    );
    assert!(
        invite.reach.len() <= 2
            && invite
                .reach
                .get(1)
                .is_none_or(|item| matches!(item, MachineInviteReachItem::Iroh(_))),
        "at most one appended Iroh reach item: {:?}",
        invite.reach
    );

    let listed = fx
        .engine
        .experimental_machine_list(ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        1,
        "listed ids: {:?}",
        listed.iter().map(|m| &m.id).collect::<Vec<_>>()
    );
    assert_eq!(listed[0].id, "alpha");
    assert!(
        matches!(
            listed[0].status,
            oc_server::generated::MachineStatus::Unpaired(_)
        ),
        "a named-but-unpaired machine reports the unpaired status: {:?}",
        listed[0].status
    );

    // Re-adding a still-unpaired machine re-issues the invite (the conflict only bites once a
    // worker has actually paired — that half is proven by the oc-core invite/join e2e).
    let again = fx
        .engine
        .experimental_machine_add(
            ctx,
            ExperimentalMachineAddRequest {
                body: MachineAddPayload {
                    name: "alpha".into(),
                    reach: vec![],
                    replace: None,
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(again.name, "alpha");
    assert_ne!(
        again.join, invite.join,
        "a fresh invite carries a fresh secret"
    );

    fx.engine
        .experimental_machine_remove(
            ctx,
            ExperimentalMachineRemoveRequest {
                name: "alpha".into(),
            },
        )
        .await
        .unwrap();

    let listed = fx
        .engine
        .experimental_machine_list(ctx, ExperimentalMachineListRequest {})
        .await
        .unwrap();
    assert!(listed.is_empty());

    // Removing an unknown machine is an error, not a silent success.
    let err = fx
        .engine
        .experimental_machine_remove(
            ctx,
            ExperimentalMachineRemoveRequest {
                name: "alpha".into(),
            },
        )
        .await;
    assert!(err.is_err());
}

//! Additional machine-tools tests (extracted from `machine/tools/tests.rs`).

use super::*;

#[tokio::test]
async fn forward_requests_permission_before_contacting_machines() {
    let host = Arc::new(DenyForward(std::sync::Mutex::new(None)));
    let tool = MachineForwardTool::new(dummy_machines());
    let error = tool
        .execute(
            json!({
                "from":{"machine":"gpu","port":3000},
                "to":{"machine":"pro","port":4000}
            }),
            tool_context(host.clone()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error.cause,
        Some(oc_tools::tool::ErrorCause::PermissionRejected(_))
    ));
    let request = host.0.lock().unwrap().clone().unwrap();
    assert_eq!(request.action, "machine_forward");
    assert_eq!(request.resources, ["gpu:3000 pro:4000"]);
    assert_eq!(request.save, Some(vec!["gpu:3000 pro:4000".into()]));
}

#[tokio::test]
async fn copy_and_move_request_file_permissions_in_upstream_order() {
    let machines = dummy_machines();
    machines.add("gpu").unwrap();
    machines.add("pro").unwrap();

    // The machines are intentionally offline. If execution proceeds past the final approval,
    // the tool reaches the peer layer and returns a different error.
    let copy_host = Arc::new(RecordingPermissionHost {
        requests: std::sync::Mutex::new(Vec::new()),
        deny: Some(("read".into(), "gpu:/data/a.bin".into())),
    });
    let error = MachineCopyTool::new(machines.clone(), false)
        .execute(
            json!({"from":"gpu:/data/a.bin","to":"pro:/srv/a.bin"}),
            tool_context(copy_host.clone()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error.cause,
        Some(oc_tools::tool::ErrorCause::PermissionRejected(_))
    ));
    let copy_requests: Vec<(String, Vec<String>)> = {
        let requests = copy_host.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| (request.action.clone(), request.resources.clone()))
            .collect()
    };
    assert_eq!(
        copy_requests,
        [
            (
                "external_directory".to_string(),
                vec!["gpu:/data/*".to_string(), "pro:/srv/*".to_string()]
            ),
            ("read".to_string(), vec!["gpu:/data/a.bin".to_string()]),
        ]
    );

    let move_host = Arc::new(RecordingPermissionHost {
        requests: std::sync::Mutex::new(Vec::new()),
        deny: Some(("edit".into(), "gpu:/data/a.bin".into())),
    });
    let error = MachineCopyTool::new(machines, true)
        .execute(
            json!({"from":"gpu:/data/a.bin","to":"pro:/srv/a.bin"}),
            tool_context(move_host.clone()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        error.cause,
        Some(oc_tools::tool::ErrorCause::PermissionRejected(_))
    ));
    let move_requests = move_host.requests.lock().unwrap();
    assert_eq!(
        move_requests
            .iter()
            .map(|request| (request.action.as_str(), request.resources.as_slice()))
            .collect::<Vec<_>>(),
        [
            (
                "external_directory",
                &["gpu:/data/*".to_string(), "pro:/srv/*".to_string()][..]
            ),
            ("read", &["gpu:/data/a.bin".to_string()][..]),
            ("edit", &["pro:/srv/a.bin".to_string()][..]),
            ("edit", &["gpu:/data/a.bin".to_string()][..]),
        ]
    );
}

#[tokio::test]
async fn relay_transfer_streams_local_to_remote_in_policy_sized_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let local_source = dir.path().join("source.bin");
    tokio::fs::write(&local_source, b"abcdefgh").await.unwrap();
    let remote_root = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(remote_root.path().join("data"))
        .await
        .unwrap();
    let remote: Arc<dyn EnvironmentDriver> =
        Arc::new(FakeEnvironment(remote_root.path().to_path_buf()));
    let from = MachineFile {
        machine: "local".into(),
        absolute: local_source.to_string_lossy().into_owned(),
        resource: format!("local:{}", local_source.display()),
        external: None,
        local: true,
    };
    let to = MachineFile {
        machine: "alpha".into(),
        absolute: "/data/result.bin".into(),
        resource: "alpha:/data/result.bin".into(),
        external: None,
        local: false,
    };
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    super::relay_copy_stream(&from, &to, None, Some(remote.clone()), 3, move || {
        count.fetch_add(1, Ordering::Relaxed);
        async { Ok(()) }
    })
    .await
    .unwrap();
    assert_eq!(
        tokio::fs::read(remote_root.path().join("data/result.bin"))
            .await
            .unwrap(),
        b"abcdefgh"
    );
    assert_eq!(writes.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn relay_transfer_streams_remote_to_local_in_policy_sized_chunks() {
    let remote_root = tempfile::tempdir().unwrap();
    tokio::fs::create_dir_all(remote_root.path().join("data"))
        .await
        .unwrap();
    tokio::fs::write(remote_root.path().join("data/source.bin"), b"abcdefgh")
        .await
        .unwrap();
    let remote: Arc<dyn EnvironmentDriver> =
        Arc::new(FakeEnvironment(remote_root.path().to_path_buf()));
    let local_root = tempfile::tempdir().unwrap();
    let from = MachineFile {
        machine: "alpha".into(),
        absolute: "/data/source.bin".into(),
        resource: "alpha:/data/source.bin".into(),
        external: None,
        local: false,
    };
    let target = local_root.path().join("result.bin");
    let to = MachineFile {
        machine: "local".into(),
        absolute: target.to_string_lossy().into_owned(),
        resource: format!("local:{}", target.display()),
        external: None,
        local: true,
    };
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    super::relay_copy_stream(&from, &to, Some(remote), None, 3, move || {
        count.fetch_add(1, Ordering::Relaxed);
        async { Ok(()) }
    })
    .await
    .unwrap();
    assert_eq!(tokio::fs::read(target).await.unwrap(), b"abcdefgh");
    assert_eq!(writes.load(Ordering::Relaxed), 0);
}

struct FakeEnvironment(PathBuf);

impl FakeEnvironment {
    fn path(&self, path: &str) -> PathBuf {
        self.0.join(path.trim_start_matches('/'))
    }
}

#[async_trait::async_trait]
impl EnvironmentDriver for FakeEnvironment {
    async fn spawn(&self, _: SpawnSpec) -> Result<SpawnOutput, EnvironmentError> {
        Err(EnvironmentError::SpawnFailed {
            message: "unused in test".into(),
        })
    }

    async fn read(
        &self,
        path: &str,
        range: Option<ReadRange>,
    ) -> Result<(FileInfo, Vec<u8>), EnvironmentError> {
        let bytes =
            tokio::fs::read(self.path(path))
                .await
                .map_err(|error| EnvironmentError::Failed {
                    path: path.into(),
                    message: error.to_string(),
                })?;
        let info = FileInfo {
            kind: FileType::File,
            size: bytes.len() as u64,
            mtime_ms: 0.0,
        };
        let selected = range
            .map_or(bytes.as_slice(), |range| {
                let start = (range.offset as usize).min(bytes.len());
                let end = start.saturating_add(range.length as usize).min(bytes.len());
                &bytes[start..end]
            })
            .to_vec();
        Ok((info, selected))
    }

    async fn write(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        tokio::fs::write(self.path(path), bytes)
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: path.into(),
                message: error.to_string(),
            })
    }

    async fn append(&self, path: &str, bytes: &[u8]) -> Result<(), EnvironmentError> {
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(self.path(path))
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: path.into(),
                message: error.to_string(),
            })?;
        file.write_all(bytes)
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: path.into(),
                message: error.to_string(),
            })
    }

    async fn stat(&self, path: &str) -> Result<FileInfo, EnvironmentError> {
        let metadata = tokio::fs::metadata(self.path(path))
            .await
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    EnvironmentError::NotFound { path: path.into() }
                } else {
                    EnvironmentError::Failed {
                        path: path.into(),
                        message: error.to_string(),
                    }
                }
            })?;
        Ok(FileInfo {
            kind: if metadata.is_dir() {
                FileType::Directory
            } else {
                FileType::File
            },
            size: metadata.len(),
            mtime_ms: 0.0,
        })
    }

    async fn list(&self, _: &str) -> Result<Vec<DirEntry>, EnvironmentError> {
        Ok(Vec::new())
    }

    async fn remove(&self, path: &str) -> Result<(), EnvironmentError> {
        tokio::fs::remove_file(self.path(path))
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: path.into(),
                message: error.to_string(),
            })
    }

    async fn move_file(&self, from: &str, to: &str) -> Result<(), EnvironmentError> {
        tokio::fs::rename(self.path(from), self.path(to))
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: from.into(),
                message: error.to_string(),
            })
    }

    async fn mkdir(&self, path: &str) -> Result<(), EnvironmentError> {
        tokio::fs::create_dir_all(self.path(path))
            .await
            .map_err(|error| EnvironmentError::Failed {
                path: path.into(),
                message: error.to_string(),
            })
    }
}

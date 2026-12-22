use super::*;
use oc_tools::host::{PermissionError as HostPermissionError, PermissionRequest};
use std::sync::Mutex as StdMutex;
use tokio_util::sync::CancellationToken;

struct Recording {
    requests: StdMutex<Vec<PermissionRequest>>,
    deny_read: Option<String>,
}

#[async_trait]
impl oc_tools::ToolHost for Recording {
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), HostPermissionError> {
        let denied = self.deny_read.as_ref().is_some_and(|resource| {
            request.action == "read" && request.resources.iter().any(|r| r == resource)
        });
        self.requests.lock().unwrap().push(request);
        if denied {
            Err(HostPermissionError::Blocked {
                message: "Permission denied: read".into(),
            })
        } else {
            Ok(())
        }
    }
}

fn ctx_for(dir: &Path, host: Arc<dyn oc_tools::ToolHost>) -> ToolContext {
    let root = dir.to_path_buf();
    ToolContext {
        automation_id: None,
        session_id: "ses_test".into(),
        message_id: "msg_test".into(),
        call_id: "call_test".into(),
        agent: "build".into(),
        directory: root.clone(),
        worktree: root,
        project_id: "prj_test".into(),
        workspace_id: None,
        global: Arc::new(oc_util::Global::resolve()),
        cancel: CancellationToken::new(),
        stop: oc_tools::tool::Stop::none(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig::default()),
        host,
        codemode: true,
    }
}

fn host() -> Arc<Recording> {
    Arc::new(Recording {
        requests: StdMutex::new(Vec::new()),
        deny_read: None,
    })
}

#[tokio::test]
async fn artifact_tool_directory_publish_reads_declared_and_skips_rest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("site/sub")).unwrap();
    std::fs::create_dir_all(dir.path().join("site/node_modules/lib")).unwrap();
    std::fs::write(dir.path().join("site/index.html"), "<h1>Folder</h1>").unwrap();
    std::fs::write(dir.path().join("site/sub/app.js"), "console.log(1)").unwrap();
    std::fs::write(dir.path().join("site/.env"), "SECRET=1").unwrap();
    std::fs::write(dir.path().join("site/node_modules/lib/index.js"), "").unwrap();
    let recording = host();
    let ctx = ctx_for(dir.path(), recording.clone() as Arc<dyn oc_tools::ToolHost>);
    let input = json!({ "directory": "site" });
    let (files, complete) = source(&input, &ctx).await.unwrap();
    assert!(complete);
    let mut keys: Vec<&str> = files.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["index.html", "sub/app.js"]);
    let resources: Vec<String> = recording
        .requests
        .lock()
        .unwrap()
        .iter()
        .flat_map(|r| r.resources.clone())
        .collect();
    assert!(resources.contains(&"site".to_string()), "{resources:?}");
    assert!(resources.contains(&"site/index.html".to_string()));
    assert!(resources.contains(&"site/sub/app.js".to_string()));
}

#[tokio::test]
async fn artifact_tool_directory_with_manifest_reads_only_declared() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("app/dist")).unwrap();
    std::fs::create_dir_all(dir.path().join("app/src")).unwrap();
    std::fs::write(dir.path().join("app/artifact.json"), r#"{"assets":"dist"}"#).unwrap();
    std::fs::write(dir.path().join("app/dist/index.html"), "<h1>App</h1>").unwrap();
    std::fs::write(dir.path().join("app/src/main.ts"), "").unwrap();
    let recording = host();
    let ctx = ctx_for(dir.path(), recording.clone() as Arc<dyn oc_tools::ToolHost>);
    let input = json!({ "directory": "app" });
    let (files, complete) = source(&input, &ctx).await.unwrap();
    assert!(complete);
    let mut keys: Vec<&str> = files.iter().map(|(k, _)| k.as_str()).collect();
    keys.sort();
    assert_eq!(keys, ["artifact.json", "dist/index.html"]);
    assert!(!files.iter().any(|(k, _)| k.contains("src")));
    let resources: Vec<String> = recording
        .requests
        .lock()
        .unwrap()
        .iter()
        .flat_map(|r| r.resources.clone())
        .collect();
    assert_eq!(
        resources
            .iter()
            .filter(|r| r.starts_with("app/"))
            .cloned()
            .collect::<Vec<_>>(),
        ["app/artifact.json", "app/dist/index.html"]
    );
}

#[tokio::test]
async fn artifact_tool_directory_refuses_symlink_and_denied_read() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("site")).unwrap();
    std::fs::write(dir.path().join("site/index.html"), "x").unwrap();
    std::fs::write(dir.path().join("secret.txt"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        dir.path().join("secret.txt"),
        dir.path().join("site/link.txt"),
    )
    .unwrap();
    #[cfg(unix)]
    let ctx = ctx_for(dir.path(), host() as Arc<dyn oc_tools::ToolHost>);
    #[cfg(unix)]
    let _error = source(&json!({ "directory": "site" }), &ctx)
        .await
        .unwrap_err();
    #[cfg(unix)]
    assert!(
        _error.message.contains("symlinks"),
        "got: {}",
        _error.message
    );
    // Denied per-file read refuses the whole publish.
    let recording = Arc::new(Recording {
        requests: StdMutex::new(Vec::new()),
        deny_read: Some("keys/credentials.json".into()),
    });
    std::fs::create_dir_all(dir.path().join("keys")).unwrap();
    std::fs::write(dir.path().join("keys/index.html"), "x").unwrap();
    std::fs::write(dir.path().join("keys/credentials.json"), "{}").unwrap();
    let ctx = ctx_for(dir.path(), recording as Arc<dyn oc_tools::ToolHost>);
    let error = source(&json!({ "directory": "keys" }), &ctx)
        .await
        .unwrap_err();
    assert!(
        error.message.contains("Permission denied: read"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn artifact_tool_both_files_and_directory_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ctx_for(dir.path(), host() as Arc<dyn oc_tools::ToolHost>);
    let error = source(
        &json!({ "directory": "site", "files": { "index.html": "" } }),
        &ctx,
    )
    .await
    .unwrap_err();
    assert_eq!(error.message, "Pass either files or directory");
}

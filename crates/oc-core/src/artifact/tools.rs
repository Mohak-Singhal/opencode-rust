//! The `opencode.tool.artifact` built-in plugin (`core/src/tool/plugin/artifact.ts`): `artifact_create`,
//! `artifact_read`, `artifact_update` and `artifact_delete` in the `opencode` namespace, registered only
//! where `experimental.artifacts` is on. `artifact_create`'s description names the providers.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use oc_tools::registry::Registry;
use oc_tools::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult,
};

use super::{CreateInput, Error, Service, UpdateInput};
use crate::app::App;
use crate::location::Location;

pub const PLUGIN_ID: &str = "opencode.tool.artifact";

const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024;

/// The tools' JSON Schemas as upstream's `definition` emits them (`scripts/artifact-schemas.ts`).
static SCHEMAS: LazyLock<Vec<(String, Value, Value)>> = LazyLock::new(|| {
    let list: Vec<Value> =
        serde_json::from_str(include_str!("../../../../assets/artifact/tools.json"))
            .expect("artifact tool schemas");
    list.into_iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap_or_default().to_string(),
                v.get("inputSchema").cloned().unwrap_or(Value::Null),
                v.get("outputSchema").cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Create,
    Read,
    Update,
    Delete,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Create => "artifact_create",
            Kind::Read => "artifact_read",
            Kind::Update => "artifact_update",
            Kind::Delete => "artifact_delete",
        }
    }
}

pub struct ArtifactTool {
    kind: Kind,
    app: Arc<App>,
    location: Arc<Location>,
    /// `artifact_create`'s description (`renderCreateDescription`), fixed when the registry was built.
    description: String,
}

/// Whether `name` (un-namespaced) is one of this plugin's tools.
pub fn is_artifact_tool(name: &str) -> bool {
    matches!(
        name,
        "artifact_create" | "artifact_read" | "artifact_update" | "artifact_delete"
    )
}

/// The four tools of a location where artifacts are on.
pub async fn tools(app: &Arc<App>, location: &Arc<Location>) -> Vec<Arc<dyn Tool>> {
    if !super::enabled(location) {
        return vec![];
    }
    let providers = super::providers(&app.plugins, &location.key).await;
    let description = super::create_description(&providers);
    [Kind::Create, Kind::Read, Kind::Update, Kind::Delete]
        .into_iter()
        .map(|kind| {
            Arc::new(ArtifactTool {
                kind,
                app: app.clone(),
                location: location.clone(),
                description: description.clone(),
            }) as Arc<dyn Tool>
        })
        .collect()
}

/// Inserts the tools where the plugin registers them: after the tools of the built-in plugins before
/// it (`opencode.tool.read`), before those after it.
pub fn insert(registry: &mut Registry, tools: Vec<Arc<dyn Tool>>) {
    crate::plugins::insert_tools(registry, PLUGIN_ID, tools);
}

fn failure(error: Error) -> ToolError {
    match error {
        Error::Defect(message) => ToolError::new(message),
        error => {
            let message = error.message();
            ToolError::with_cause(message.clone(), ErrorCause::Error(message))
        }
    }
}

fn opt_string(input: &Value, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_str).map(str::to_string)
}

fn permission_failure(error: oc_tools::host::PermissionError) -> ToolError {
    use oc_tools::host::PermissionError as P;
    match error {
        P::Declined => ToolError::declined(),
        P::LocationClosed => ToolError::location_closed(),
        P::Corrected { feedback } => {
            ToolError::with_cause(feedback.clone(), ErrorCause::PermissionRejected(feedback))
        }
        P::Blocked { message } => {
            ToolError::with_cause(message.clone(), ErrorCause::PermissionRejected(message))
        }
        P::Other { message } => ToolError::with_cause(message.clone(), ErrorCause::Error(message)),
    }
}

/// The given files, or a folder's, which are the whole artifact.
async fn source(input: &Value, ctx: &ToolContext) -> Result<(super::Files, bool), ToolError> {
    let has_files = input.get("files").is_some_and(|v| !v.is_null());
    let directory = opt_string(input, "directory");
    if has_files && directory.is_none() {
        let files = super::string_entries(input.get("files").unwrap_or(&Value::Null))
            .into_iter()
            .map(|(k, v)| (k, v.into_bytes()))
            .collect();
        return Ok((files, false));
    }
    if has_files || directory.is_none() {
        return Err(ToolError::new("Pass either files or directory"));
    }
    let directory = directory.expect("checked above");
    let files = read_folder(&directory, ctx).await?;
    Ok((files, true))
}

/// Reads a folder the caller may read: with `artifact.json` only what it declares, and every
/// file's own read rules checked before any bytes are. Symlinks inside it are refused, so nothing
/// outside it is published.
async fn read_folder(directory: &str, ctx: &ToolContext) -> Result<super::Files, ToolError> {
    let unable = || ToolError::new(format!("Unable to read {directory}"));
    let folder = oc_tools::file_access::authorize_read(ctx, directory, None)
        .await
        .map_err(permission_failure)?;
    // A folder is read where it really is. When that's outside the working directory and
    // project, as through a symlinked folder or parent, reading it there needs approval too.
    let root = canonical(&folder.absolute);
    let cwd = canonical(&ctx.directory);
    let worktree = canonical(&ctx.worktree);
    let inside = |base: &Path| root.starts_with(base);
    if !inside(&cwd)
        && (worktree == Path::new("/") || !inside(&worktree))
        && root != folder.absolute
    {
        oc_tools::file_access::authorize_read(ctx, &root.to_string_lossy(), None)
            .await
            .map_err(permission_failure)?;
    }
    let resource_of = |rel: &str| {
        if folder.resource == "." {
            rel.to_string()
        } else if rel.is_empty() {
            folder.resource.clone()
        } else {
            format!("{}/{rel}", folder.resource.trim_end_matches('/'))
        }
    };
    match tokio::fs::metadata(&root).await {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(ToolError::new(format!(
                "{} is not a folder",
                folder.resource
            )));
        }
        Err(_) => return Err(unable()),
    }
    // The manifest, when it is a regular file, declares what else may be read.
    let manifest_path = root.join(super::MANIFEST_FILE);
    let declared = match tokio::fs::symlink_metadata(&manifest_path).await {
        Ok(m) if m.is_file() => {
            let rel = super::MANIFEST_FILE;
            ctx.host
                .ask_permission(ctx.permission(
                    "read",
                    vec![resource_of(rel)],
                    Some(vec!["*".into()]),
                    None,
                ))
                .await
                .map_err(permission_failure)?;
            let raw = tokio::fs::read(&manifest_path)
                .await
                .map_err(|_| unable())?;
            Some(super::read_manifest(&raw).map_err(failure)?)
        }
        Ok(_) => {
            return Err(ToolError::new(format!(
                "Can't publish {}: symlinks and special files aren't published",
                super::MANIFEST_FILE
            )));
        }
        Err(_) => None,
    };
    let mut pending: Vec<String> = match &declared {
        Some(parsed) => {
            let mut roots: Vec<String> = Vec::new();
            if let Some(assets) = &parsed.manifest.assets {
                roots.push(assets.clone());
            }
            if let Some(server) = &parsed.manifest.server {
                roots.push(server.clone());
            }
            roots.extend(parsed.migrations.iter().cloned());
            roots
        }
        None => vec![String::new()],
    };
    let mut found: Vec<(String, u64)> = Vec::new();
    let mut index = 0;
    while index < pending.len() {
        let rel = pending[index].clone();
        index += 1;
        let abs = if rel.is_empty() {
            root.clone()
        } else {
            root.join(&rel)
        };
        let meta = match tokio::fs::symlink_metadata(&abs).await {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_dir() {
            let dir = abs.clone();
            let mut entries: Vec<std::ffi::OsString> =
                match tokio::task::spawn_blocking(move || {
                    std::fs::read_dir(&dir).map(|rd| rd.flatten().map(|e| e.file_name()).collect())
                })
                .await
                {
                    Ok(Ok(names)) => names,
                    _ => return Err(unable()),
                };
            entries.sort();
            for entry in entries {
                let name = entry.to_string_lossy().into_owned();
                if name.starts_with('.') || name == "node_modules" {
                    continue;
                }
                pending.push(if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                });
            }
            continue;
        }
        if !meta.is_file() {
            return Err(ToolError::new(format!(
                "Can't publish {rel}: symlinks and special files aren't published"
            )));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(ToolError::new(format!(
                "{rel} is over the 25 MiB limit for one file"
            )));
        }
        found.push((rel, meta.len()));
    }
    if found.iter().map(|(_, size)| *size).sum::<u64>() > MAX_TOTAL_BYTES {
        return Err(ToolError::new("The folder is over the 100 MiB limit"));
    }
    // Every file's own read rules apply, before any of it is read or published.
    if !found.is_empty() {
        let resources: Vec<String> = found.iter().map(|(rel, _)| resource_of(rel)).collect();
        ctx.host
            .ask_permission(ctx.permission("read", resources, Some(vec!["*".into()]), None))
            .await
            .map_err(permission_failure)?;
    }
    let mut out: super::Files = Vec::new();
    if let Some(parsed) = &declared {
        let _ = parsed;
        let raw = tokio::fs::read(&manifest_path)
            .await
            .map_err(|_| unable())?;
        out.push((super::MANIFEST_FILE.to_string(), raw));
    }
    // `artifact.json` itself is read above; the walk re-discovers it only in the no-manifest
    // branch (where there is none), so `found` never contains it twice.
    for (rel, _) in &found {
        if rel == super::MANIFEST_FILE {
            continue;
        }
        let bytes = tokio::fs::read(root.join(rel))
            .await
            .map_err(|_| unable())?;
        out.push((rel.clone(), bytes));
    }
    Ok(out)
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Publishing past this server needs an explicit allow: a blanket `"permission": "allow"` doesn't
/// grant it (`artifact_publish`, permission `explicitActions`).
fn publish_authorize(ctx: &ToolContext, title: &str) -> Option<super::AuthorizeFn> {
    let ctx = ctx.clone();
    let title = title.to_string();
    Some(Arc::new(move |target: super::Target| {
        let ctx = ctx.clone();
        let title = title.clone();
        Box::pin(async move {
            let resource = format!("{}:{}", target.destination, target.visibility);
            let mut metadata = Map::new();
            metadata.insert("title".into(), json!(title));
            metadata.insert("provider".into(), json!(target.provider));
            metadata.insert("destination".into(), json!(target.destination));
            metadata.insert("visibility".into(), json!(target.visibility));
            ctx.host
                .ask_permission(ctx.permission(
                    "artifact_publish",
                    vec![resource.clone()],
                    Some(vec![resource]),
                    Some(metadata),
                ))
                .await
                .map_err(|error| match error {
                    oc_tools::host::PermissionError::Corrected { feedback } => feedback,
                    oc_tools::host::PermissionError::Blocked { message }
                    | oc_tools::host::PermissionError::Other { message } => message,
                    oc_tools::host::PermissionError::Declined => {
                        "The user declined this tool call".into()
                    }
                    oc_tools::host::PermissionError::LocationClosed => "Location is closed".into(),
                })
        })
    }))
}

#[async_trait]
impl Tool for ArtifactTool {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            namespace: Some("opencode".into()),
            permission: None,
            codemode: true,
            pinned: false,
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let description = match self.kind {
            Kind::Create => self.description.clone(),
            Kind::Read => {
                "Read an artifact's metadata and file contents so you can inspect or update it. Binary files and text past 64 KiB a file or 256 KiB in all are listed in omitted with their byte size instead."
                    .into()
            }
            Kind::Update => "Replace an existing artifact's files at the same ID and URL. Files a read listed in omitted are kept unless you send that path, and can be overwritten but not deleted; text files you were shown and leave out are removed. A directory is the whole artifact, so a file it no longer has is removed.".into(),
            Kind::Delete => "Delete an artifact and remove its stored copy.".into(),
        };
        let (input, output) = SCHEMAS
            .iter()
            .find(|(name, _, _)| name == self.kind.name())
            .map(|(_, i, o)| (i.clone(), o.clone()))
            .unwrap_or((Value::Null, Value::Null));
        ToolDefinition::new(format!("opencode_{}", self.kind.name()), description, input)
            .with_output(Some(output))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let service = Service::new(&self.app, &self.location);
        match self.kind {
            Kind::Create => {
                let (files, _complete) = source(&input, &ctx).await?;
                let title = opt_string(&input, "title").unwrap_or_default();
                let info = service
                    .create_with(
                        CreateInput {
                            files,
                            entry: opt_string(&input, "entry"),
                            provider: opt_string(&input, "provider"),
                            visibility: opt_string(&input, "visibility"),
                            session_id: Some(ctx.session_id.clone()),
                            title: title.clone(),
                        },
                        publish_authorize(&ctx, &title),
                    )
                    .await
                    .map_err(failure)?;
                let content = format!(
                    "Published {} ({} via {}): {}",
                    info.title, info.id, info.provider, info.url
                );
                Ok(ToolResult::text(content)
                    .with_output(serde_json::to_value(&info).unwrap_or(Value::Null)))
            }
            Kind::Read => {
                let id = opt_string(&input, "id").unwrap_or_default();
                let content = service.get(&id).await.map_err(failure)?;
                let count = content
                    .get("files")
                    .and_then(Value::as_object)
                    .map(|m| m.len())
                    .unwrap_or(0);
                let omitted = content
                    .get("omitted")
                    .and_then(Value::as_object)
                    .map(|m| {
                        m.iter()
                            .map(|(path, bytes)| format!("{path} ({bytes} bytes)"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let text = format!(
                    "{} ({} · {count} files){}",
                    content
                        .pointer("/info/title")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    content
                        .pointer("/info/id")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    if omitted.is_empty() {
                        String::new()
                    } else {
                        format!("; omitted: {omitted}")
                    },
                );
                Ok(ToolResult::text(text).with_output(content))
            }
            Kind::Update => {
                let id = opt_string(&input, "id").unwrap_or_default();
                let (files, complete) = source(&input, &ctx).await?;
                let title_for_prompt = opt_string(&input, "title").unwrap_or_else(|| id.clone());
                let info = service
                    .update_with(
                        &id,
                        UpdateInput {
                            title: opt_string(&input, "title"),
                            files,
                            entry: opt_string(&input, "entry"),
                            session_id: Some(ctx.session_id.clone()),
                            complete,
                        },
                        publish_authorize(&ctx, &title_for_prompt),
                    )
                    .await
                    .map_err(failure)?;
                let content = format!("Updated {} ({}): {}", info.title, info.id, info.url);
                Ok(ToolResult::text(content)
                    .with_output(serde_json::to_value(&info).unwrap_or(Value::Null)))
            }
            Kind::Delete => {
                let id = opt_string(&input, "id").unwrap_or_default();
                service.remove(&id).await.map_err(failure)?;
                Ok(ToolResult::text(format!("Deleted {id}"))
                    .with_output(json!({ "id": id, "deleted": true })))
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
        async fn ask_permission(
            &self,
            request: PermissionRequest,
        ) -> Result<(), HostPermissionError> {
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
        let ctx = ctx_for(dir.path(), host() as Arc<dyn oc_tools::ToolHost>);
        let error = source(&json!({ "directory": "site" }), &ctx)
            .await
            .unwrap_err();
        #[cfg(unix)]
        assert!(error.message.contains("symlinks"), "got: {}", error.message);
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
}

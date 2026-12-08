//! `cd` (`packages/core/src/tool/plugin/cd.ts`): change the session's working directory across
//! the local host or any paired remote machine (behind the `machines` feature flag).

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::file_access::{self, Kind};
use crate::host::{MachineCdProbe, SessionCwdInfo};
use crate::tool::{
    DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult,
    decode, meta,
};

pub const NAME: &str = "cd";

const SCHEMA: &str = include_str!("../../schemas/cd.json");
const LEAF: &str = "Unable to change directory";

pub const DESCRIPTION: &str = "Change the session's working directory.\n\nMoves the session to another directory on this machine or on a paired remote machine (<machine>:<path>, or local:<path> to return to this host). Subsequent relative tool paths and commands resolve from the new directory.";

#[derive(Deserialize)]
struct Input {
    path: String,
}

fn is_machine_name(name: &str) -> bool {
    if name == "local" || name.len() < 2 || name.len() > 63 {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Splits `<machine>:<rest>` when `<machine>` is a valid machine name (never matching a 1-char Windows drive).
pub fn split_machine_prefix(input: &str) -> Option<(&str, &str)> {
    let colon = input.find(':')?;
    let prefix = &input[..colon];
    if prefix == "local" || is_machine_name(prefix) {
        Some((prefix, &input[colon + 1..]))
    } else {
        None
    }
}

pub struct CdTool;

#[async_trait]
impl Tool for CdTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            codemode: true,
            ..ToolOptions::default()
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition(NAME, DESCRIPTION, SCHEMA)
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        let current = ctx
            .host
            .session_cwd(&ctx.session_id)
            .await
            .map_err(|e| ToolError::new(format!("{LEAF}: {e}")))?;

        let (target_machine, raw_path): (Option<String>, &str) =
            match split_machine_prefix(&input.path) {
                Some(("local", rest)) => (None, if rest.is_empty() { "." } else { rest }),
                Some((machine, rest)) => (
                    Some(machine.to_string()),
                    if rest.is_empty() { "~" } else { rest },
                ),
                None => match current.as_ref() {
                    Some(cwd) if cwd.environment_id != "local" => {
                        (Some(cwd.environment_id.clone()), input.path.as_str())
                    }
                    _ => (None, input.path.as_str()),
                },
            };

        if let Some(machine) = target_machine {
            let cur_base = current
                .as_ref()
                .filter(|c| c.environment_id == machine)
                .map(|c| c.absolute.as_str());
            // Authorize machine access / external directory intent before probing.
            super::assert(
                &ctx,
                "external_directory",
                vec![format!("{machine}:*")],
                Some(vec![format!("{machine}:*")]),
                Some(meta(vec![(
                    "filepath",
                    json!(format!("{machine}:{raw_path}")),
                )])),
            )
            .await
            .map_err(super::perm(LEAF))?;

            let probe = ctx
                .host
                .machine_cd_probe(&machine, raw_path, cur_base)
                .await;
            let absolute = match probe {
                MachineCdProbe::Directory { absolute, .. } => absolute,
                MachineCdProbe::NotFound(p) => {
                    return Err(ToolError::new(format!(
                        "Directory not found: {machine}:{p}"
                    )));
                }
                MachineCdProbe::NotDirectory(p) => {
                    return Err(ToolError::new(format!("Not a directory: {machine}:{p}")));
                }
                MachineCdProbe::Offline(m) => {
                    return Err(ToolError::new(format!("Machine {m} is offline.")));
                }
                MachineCdProbe::UnknownMachine(m) => {
                    return Err(ToolError::new(format!("Unknown machine: {m}")));
                }
                MachineCdProbe::Failed(msg) => {
                    return Err(ToolError::new(format!("{LEAF}: {msg}")));
                }
            };

            let next = SessionCwdInfo {
                kind: "machine".to_string(),
                environment_id: machine.clone(),
                absolute: absolute.clone(),
            };
            ctx.host
                .session_set_cwd(&ctx.session_id, Some(&next))
                .await
                .map_err(|e| ToolError::new(format!("{LEAF}: {e}")))?;

            let display = format!("{machine}:{absolute}");
            let output = format!("Changed working directory to {display}");
            return Ok(ToolResult::text(output.clone())
                .with_output(Value::String(output))
                .with_metadata(meta(vec![("cwd", json!(display))])));
        }

        // Local directory target
        let base_dir: PathBuf = current
            .as_ref()
            .filter(|c| c.environment_id == "local")
            .map(|c| PathBuf::from(&c.absolute))
            .unwrap_or_else(|| ctx.directory.clone());

        let resolved = file_access::resolve_in(
            &base_dir,
            &ctx.worktree,
            &ctx.global.home,
            raw_path,
            Some(Kind::Directory),
        );
        // External-directory approval runs BEFORE probing the local filesystem so unapproved paths cannot leak existence.
        file_access::authorize_external(&ctx, &[&resolved], None)
            .await
            .map_err(super::perm(LEAF))?;

        let meta_res = tokio::fs::metadata(&resolved.absolute).await;
        match meta_res {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(ToolError::new(format!(
                    "Not a directory: {}",
                    resolved.absolute.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ToolError::new(format!(
                    "Directory not found: {}",
                    resolved.absolute.display()
                )));
            }
            Err(e) => return Err(ToolError::new(format!("{LEAF}: {e}"))),
        }

        let canonical = tokio::fs::canonicalize(&resolved.absolute)
            .await
            .unwrap_or_else(|_| resolved.absolute.clone());
        let abs_str = canonical.to_string_lossy().to_string();

        let ctx_canonical = tokio::fs::canonicalize(&ctx.directory)
            .await
            .unwrap_or_else(|_| ctx.directory.clone());
        let next = if Path::new(&abs_str) == ctx_canonical {
            None
        } else {
            Some(SessionCwdInfo {
                kind: "local".to_string(),
                environment_id: "local".to_string(),
                absolute: abs_str.clone(),
            })
        };
        ctx.host
            .session_set_cwd(&ctx.session_id, next.as_ref())
            .await
            .map_err(|e| ToolError::new(format!("{LEAF}: {e}")))?;

        let output = format!("Changed working directory to {abs_str}");
        Ok(ToolResult::text(output.clone())
            .with_output(Value::String(output))
            .with_metadata(meta(vec![("cwd", json!(abs_str))])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{PermissionError, PermissionRequest, ToolHost};
    use crate::tool::ToolConfig;
    use oc_util::Global;
    use parking_lot::Mutex;
    use std::sync::Arc;

    #[derive(Default)]
    struct CdMockHost {
        cwd: Mutex<Option<SessionCwdInfo>>,
        deny: bool,
        perms: Mutex<Vec<PermissionRequest>>,
        probe_answer: Mutex<Option<MachineCdProbe>>,
    }

    #[async_trait]
    impl ToolHost for CdMockHost {
        async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
            self.perms.lock().push(request);
            if self.deny {
                Err(PermissionError::Blocked {
                    message: "blocked".into(),
                })
            } else {
                Ok(())
            }
        }

        async fn session_cwd(&self, _session_id: &str) -> Result<Option<SessionCwdInfo>, String> {
            Ok(self.cwd.lock().clone())
        }

        async fn session_set_cwd(
            &self,
            _session_id: &str,
            cwd: Option<&SessionCwdInfo>,
        ) -> Result<(), String> {
            *self.cwd.lock() = cwd.cloned();
            Ok(())
        }

        async fn machine_cd_probe(
            &self,
            machine: &str,
            _raw_path: &str,
            _current_cwd: Option<&str>,
        ) -> MachineCdProbe {
            self.probe_answer
                .lock()
                .clone()
                .unwrap_or_else(|| MachineCdProbe::UnknownMachine(machine.to_string()))
        }
    }

    #[tokio::test]
    async fn cd_local_and_machine_updates_session_cwd_and_checks_external_first() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let outside = tempfile::tempdir().unwrap();

        let mut global = Global::resolve();
        global.data = dir.path().join("data");
        global.tmp = dir.path().join("tmp");
        global.home = dir.path().join("home");

        let host = Arc::new(CdMockHost::default());
        let ctx = ToolContext {
            codemode: false,
            automation_id: None,
            session_id: "ses_test".into(),
            message_id: "msg_1".into(),
            call_id: "call_1".into(),
            agent: "build".into(),
            directory: dir.path().to_path_buf(),
            worktree: dir.path().to_path_buf(),
            project_id: "prj".into(),
            workspace_id: None,
            global: Arc::new(global),
            cancel: tokio_util::sync::CancellationToken::new(),
            stop: Default::default(),
            progress: Arc::new(|_| {}),
            config: Arc::new(ToolConfig::default()),
            host: host.clone(),
        };

        // Move into internal subdirectory
        let res = CdTool
            .execute(json!({ "path": "sub" }), ctx.clone())
            .await
            .unwrap();
        assert!(
            res.output
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap()
                .contains("sub")
        );
        assert!(host.cwd.lock().is_some());

        // Move to remote machine
        *host.probe_answer.lock() = Some(MachineCdProbe::Directory {
            absolute: "/srv/app".into(),
            home: "/home/dev".into(),
        });
        let res = CdTool
            .execute(json!({ "path": "worker-1:/srv/app" }), ctx.clone())
            .await
            .unwrap();
        assert_eq!(
            res.output,
            Some(json!("Changed working directory to worker-1:/srv/app"))
        );
        assert_eq!(host.cwd.lock().as_ref().unwrap().environment_id, "worker-1");

        // Return to local host
        let res = CdTool
            .execute(json!({ "path": "local:." }), ctx.clone())
            .await
            .unwrap();
        assert!(
            res.output
                .as_ref()
                .and_then(|v| v.as_str())
                .unwrap()
                .contains(
                    &dir.path()
                        .canonicalize()
                        .unwrap()
                        .to_string_lossy()
                        .to_string()
                )
        );
        assert!(host.cwd.lock().is_none());

        // External directory blocked before statting nonexistent external path
        let deny_host = Arc::new(CdMockHost {
            deny: true,
            ..Default::default()
        });
        let mut deny_ctx = ctx;
        deny_ctx.host = deny_host.clone();
        let err = CdTool
            .execute(
                json!({ "path": outside.path().join("nope").to_string_lossy() }),
                deny_ctx,
            )
            .await
            .unwrap_err();
        assert!(err.message.contains("Unable to change directory"));
        assert!(!deny_host.perms.lock().is_empty());
    }
}

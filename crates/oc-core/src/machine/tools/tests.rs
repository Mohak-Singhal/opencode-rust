//! Unit tests for `machine::tools`.

use super::*;
use crate::environment::{
    DirEntry, EnvironmentError, FileInfo, FileType, ReadRange, SpawnOutput, SpawnSpec,
};
use oc_tools::tool::{Tool, effective_name};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

fn dummy_machines() -> Arc<Machines> {
    let dir = tempfile::tempdir().unwrap();
    let db = oc_storage::Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
    Machines::new(db, dir.keep())
}

struct ListHost;

#[async_trait]
impl oc_tools::ToolHost for ListHost {
    async fn ask_permission(
        &self,
        _: oc_tools::host::PermissionRequest,
    ) -> Result<(), oc_tools::host::PermissionError> {
        Ok(())
    }
}

struct DenyForward(std::sync::Mutex<Option<oc_tools::host::PermissionRequest>>);

#[async_trait]
impl oc_tools::ToolHost for DenyForward {
    async fn ask_permission(
        &self,
        request: oc_tools::host::PermissionRequest,
    ) -> Result<(), oc_tools::host::PermissionError> {
        *self.0.lock().unwrap() = Some(request);
        Err(oc_tools::host::PermissionError::Blocked {
            message: "blocked in test".into(),
        })
    }
}

struct RecordingPermissionHost {
    requests: std::sync::Mutex<Vec<oc_tools::host::PermissionRequest>>,
    deny: Option<(String, String)>,
}

#[async_trait]
impl oc_tools::ToolHost for RecordingPermissionHost {
    async fn ask_permission(
        &self,
        request: oc_tools::host::PermissionRequest,
    ) -> Result<(), oc_tools::host::PermissionError> {
        let denied = self.deny.as_ref().is_some_and(|(action, resource)| {
            &request.action == action && request.resources.iter().any(|item| item == resource)
        });
        self.requests.lock().unwrap().push(request);
        if denied {
            Err(oc_tools::host::PermissionError::Blocked {
                message: "blocked in test".into(),
            })
        } else {
            Ok(())
        }
    }
}

fn tool_context(host: Arc<dyn oc_tools::ToolHost>) -> ToolContext {
    let root = std::env::temp_dir();
    ToolContext {
        automation_id: None,
        session_id: "ses_test".into(),
        message_id: "msg_test".into(),
        call_id: "call_test".into(),
        agent: "build".into(),
        directory: root.clone(),
        worktree: root,
        project_id: "project_test".into(),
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

mod more;

#[test]
fn list_tool_matches_code_mode_registration_contract() {
    let tool = MachineListTool::new(dummy_machines());
    assert_eq!(tool.name(), "list");
    assert_eq!(
        effective_name(tool.name(), tool.options().namespace.as_deref()),
        "machine_list"
    );
    assert!(tool.options().codemode);
    let definition = tool.definition(&DefinitionContext::default());
    assert_eq!(definition.name, "machine_list");
    assert_eq!(definition.input_schema["additionalProperties"], false);
    assert_eq!(
        definition.output_schema.as_ref().unwrap()["required"],
        json!(["machines"])
    );
    assert_eq!(namespace().name, "machine");
}

#[test]
fn port_tools_match_code_mode_schemas_and_validate_ports() {
    let forward = MachineForwardTool::new(dummy_machines());
    assert_eq!(forward.name(), "forward");
    assert!(forward.options().codemode);
    let definition = forward.definition(&DefinitionContext::default());
    assert_eq!(definition.name, "machine_forward");
    assert_eq!(
        definition.input_schema["properties"]["from"]["properties"]["port"]["minimum"],
        1
    );
    assert_eq!(
        definition.input_schema["properties"]["to"]["properties"]["port"]["maximum"],
        65535
    );
    assert_eq!(
        parse_port_map(
            &json!({"from":{"machine":"gpu","port":1},"to":{"machine":"pro","port":65535}})
        )
        .unwrap(),
        ("gpu".into(), 1, "pro".into(), 65535)
    );
    assert!(
        parse_port_map(
            &json!({"from":{"machine":"gpu","port":0},"to":{"machine":"pro","port":80}})
        )
        .is_err()
    );
    assert!(
        parse_port_map(
            &json!({"from":{"machine":"gpu","port":65536},"to":{"machine":"pro","port":80}})
        )
        .is_err()
    );

    let unforward = MachineUnforwardTool::new(dummy_machines());
    let definition = unforward.definition(&DefinitionContext::default());
    assert_eq!(definition.name, "machine_unforward");
    assert_eq!(
        definition.output_schema.as_ref().unwrap()["required"],
        json!(["removed"])
    );
}

#[test]
fn copy_and_move_tools_match_the_upstream_code_mode_contract() {
    for (moving, name) in [(false, "machine_copy"), (true, "machine_move")] {
        let tool = MachineCopyTool::new(dummy_machines(), moving);
        assert_eq!(tool.name(), if moving { "move" } else { "copy" });
        assert_eq!(
            effective_name(tool.name(), tool.options().namespace.as_deref()),
            name
        );
        assert!(tool.options().codemode);
        let definition = tool.definition(&DefinitionContext::default());
        assert_eq!(definition.name, name);
        if moving {
            assert!(
                definition
                    .description
                    .contains("source is removed once the copy is written")
            );
        }
        assert_eq!(definition.input_schema["required"], json!(["from", "to"]));
        assert_eq!(
            definition.output_schema.as_ref().unwrap()["required"],
            json!(["from", "to"])
        );
    }
    assert_eq!(normalize_posix("/srv/../tmp/./file"), "/tmp/file");
}

#[test]
fn machine_file_paths_follow_environment_path_rules() {
    let machines = dummy_machines();
    machines.add("alpha").unwrap();
    let local_home = std::path::Path::new("/Users/test");
    let worktree = std::path::Path::new("/tmp/project");
    let target = resolve_machine_file(
        &machines,
        None,
        "alpha:/srv/../data/file.bin",
        local_home,
        worktree,
    )
    .unwrap()
    .unwrap();
    assert_eq!(target.absolute, "/data/file.bin");
    assert_eq!(target.resource, "alpha:/data/file.bin");
    assert_eq!(target.external.as_deref(), Some("alpha:/data/*"));
    assert!(
        resolve_machine_file(&machines, None, "alpha:relative.bin", local_home, worktree).is_err()
    );
    assert!(
        resolve_machine_file(&machines, None, "alpha:~/file.bin", local_home, worktree).is_err()
    );

    let cwd = oc_tools::host::SessionCwdInfo {
        kind: "machine".into(),
        environment_id: "alpha".into(),
        absolute: "/home/alpha/project".into(),
    };
    let target = resolve_machine_file(
        &machines,
        Some(&cwd),
        "child/file.bin",
        local_home,
        worktree,
    )
    .unwrap()
    .unwrap();
    assert_eq!(target.absolute, "/home/alpha/project/child/file.bin");
    assert!(target.external.is_none());
    let target = resolve_machine_file(&machines, Some(&cwd), "../file.bin", local_home, worktree)
        .unwrap()
        .unwrap();
    assert_eq!(target.external.as_deref(), Some("alpha:/home/alpha/*"));
}

#[test]
fn local_machine_paths_resolve_against_home_and_session_cwd() {
    let machines = dummy_machines();
    machines.add("alpha").unwrap();
    let home = std::path::PathBuf::from(if cfg!(windows) {
        r"C:\home\test"
    } else {
        "/home/test"
    });
    let worktree = std::path::PathBuf::from(if cfg!(windows) {
        r"C:\srv\project"
    } else {
        "/srv/project"
    });
    let explicit = resolve_machine_file(
        &machines,
        None,
        "local:~/data/../file.bin",
        &home,
        &worktree,
    )
    .unwrap()
    .unwrap();
    assert!(explicit.local);
    let explicit_path = home.join("file.bin");
    assert_eq!(explicit.absolute, explicit_path.display().to_string());
    assert_eq!(
        explicit.resource,
        format!("local:{}", explicit_path.display())
    );
    let external = format!("local:{}", home.parent().unwrap().join("*").display());
    assert_eq!(explicit.external.as_deref(), Some(external.as_str()));

    let cwd_path = worktree.join("subdir");
    let cwd = oc_tools::host::SessionCwdInfo {
        kind: "local".into(),
        environment_id: "local".into(),
        absolute: cwd_path.display().to_string(),
    };
    let relative = resolve_machine_file(&machines, Some(&cwd), "../input.bin", &home, &worktree)
        .unwrap()
        .unwrap();
    assert_eq!(
        relative.absolute,
        worktree.join("input.bin").display().to_string()
    );
    assert!(relative.local);
    assert!(
        !resolve_machine_file(&machines, None, "alpha:/remote.bin", &home, &worktree)
            .unwrap()
            .unwrap()
            .local
    );
}

#[test]
fn registration_is_gated_and_exposes_the_expected_namespace() {
    let machines = dummy_machines();
    let mut registry = oc_tools::Registry::new();
    register(&mut registry, machines.clone(), false);
    assert!(registry.list().is_empty());
    assert!(registry.namespaces().is_empty());

    register(&mut registry, machines, true);
    assert_eq!(
        registry
            .list()
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        [
            "machine_list",
            "machine_copy",
            "machine_move",
            "machine_forward",
            "machine_unforward"
        ]
    );
    assert_eq!(
        registry
            .namespaces()
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>(),
        ["machine"]
    );
}

#[tokio::test]
async fn list_returns_machine_status_without_internal_connection_fields() {
    let machines = dummy_machines();
    machines.add("waiting").unwrap();
    let tool = MachineListTool::new(machines);
    let context = tool_context(Arc::new(ListHost));
    let result = tool.execute(json!({}), context).await.unwrap();
    assert_eq!(
        result.output,
        Some(json!({"machines":[{"id":"waiting","online":false,"paired":false}]}))
    );
}

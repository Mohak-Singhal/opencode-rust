//! Model-facing tools for remote machines.

use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::environment::EnvironmentDriver;
use crate::machine::Machines;
use oc_tools::tool::{
    DefinitionContext, Namespace, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult,
};

pub const NAMESPACE: &str = "machine";

/// Register the machine namespace when its feature and plugin are enabled at this location.
pub fn register(registry: &mut oc_tools::Registry, machines: Arc<Machines>, enabled: bool) {
    if !enabled {
        return;
    }
    let _ = registry.namespace(namespace());
    let _ = registry.add(Arc::new(MachineListTool::new(machines.clone())));
    let _ = registry.add(Arc::new(MachineCopyTool::new(machines.clone(), false)));
    let _ = registry.add(Arc::new(MachineCopyTool::new(machines.clone(), true)));
    let _ = registry.add(Arc::new(MachineForwardTool::new(machines.clone())));
    let _ = registry.add(Arc::new(MachineUnforwardTool::new(machines.clone())));
}

pub fn namespace() -> Namespace {
    Namespace {
        name: NAMESPACE.into(),
        description: "The other computers this server can work on. See which machines exist and which are connected, to pick one or to run the same thing on several. Use a machine by naming it in a path, such as gpu:~/project, for the file tools or as the shell tool's workdir. Copy or move a file between two machines, or map a port on one to a port on another; the machines connect to each other directly for it.".into(),
    }
}

pub struct MachineListTool {
    machines: Arc<Machines>,
}

impl MachineListTool {
    pub fn new(machines: Arc<Machines>) -> Self {
        Self { machines }
    }
}

#[async_trait]
impl Tool for MachineListTool {
    fn name(&self) -> &str {
        "list"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::codemode(NAMESPACE)
    }

    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        ToolDefinition::new(
            "machine_list",
            "List the machines: each one's name (id), whether it is connected (online), whether it has joined (paired, false while it is still waiting to join), and its system and chip (os, arch) while it is connected.",
            json!({"type":"object","properties":{},"additionalProperties":false}),
        )
        .with_output(Some(json!({
            "type":"object",
            "properties":{"machines":{"type":"array","items":{
                "type":"object",
                "properties":{
                    "id":{"type":"string"},
                    "online":{"type":"boolean"},
                    "paired":{"type":"boolean"},
                    "os":{"type":"string"},
                    "arch":{"type":"string"}
                },
                "required":["id","online","paired"],
                "additionalProperties":false
            }}},
            "required":["machines"],
            "additionalProperties":false
        })))
    }

    async fn execute(&self, _: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        let machines = self
            .machines
            .list()
            .into_iter()
            .map(|machine| {
                let mut value = json!({
                    "id": machine.id,
                    "online": machine.online,
                    "paired": machine.paired
                });
                if let Some(os) = machine.os {
                    value["os"] = Value::String(os);
                }
                if let Some(arch) = machine.arch {
                    value["arch"] = Value::String(arch);
                }
                value
            })
            .collect::<Vec<_>>();
        Ok(ToolResult::default().with_output(json!({"machines": machines})))
    }
}

pub struct MachineForwardTool {
    machines: Arc<Machines>,
}

impl MachineForwardTool {
    pub fn new(machines: Arc<Machines>) -> Self {
        Self { machines }
    }
}

#[async_trait]
impl Tool for MachineForwardTool {
    fn name(&self) -> &str {
        "forward"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::codemode(NAMESPACE)
    }

    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        ToolDefinition::new(
            "machine_forward",
            "Map a loopback port on one machine to a loopback port on another: each connection to `from` reaches `to`, directly between the two machines, until `machine.unforward` or either machine disconnects. Returns the forward's id.",
            port_map_schema(),
        )
        .with_output(Some(json!({
            "type":"object",
            "properties":{"id":{"type":"string"}},
            "required":["id"],
            "additionalProperties":false
        })))
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolResult, ToolError> {
        let (from_machine, from_port, to_machine, to_port) = parse_port_map(&input)?;
        let from = format!("{from_machine}:{from_port}");
        let to = format!("{to_machine}:{to_port}");
        context
            .host
            .ask_permission(context.permission(
                "machine_forward",
                vec![format!("{from} {to}")],
                Some(vec![format!("{from} {to}")]),
                None,
            ))
            .await
            .map_err(|error| error.into_tool_error("Unable to forward the port"))?;
        let id = self
            .machines
            .forward(&from_machine, from_port, &to_machine, to_port)
            .await
            .map_err(|error| {
                ToolError::caused_by("Unable to forward the port", error.to_string())
            })?;
        let mut result = ToolResult::text(format!("Forwarding {from} to {to} ({id})."));
        result.output = Some(json!({"id": id}));
        Ok(result)
    }
}

pub struct MachineUnforwardTool {
    machines: Arc<Machines>,
}

impl MachineUnforwardTool {
    pub fn new(machines: Arc<Machines>) -> Self {
        Self { machines }
    }
}

#[async_trait]
impl Tool for MachineUnforwardTool {
    fn name(&self) -> &str {
        "unforward"
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::codemode(NAMESPACE)
    }

    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        ToolDefinition::new(
            "machine_unforward",
            "End a forward `machine.forward` started.",
            json!({
                "type":"object",
                "properties":{"id":{"type":"string","description":"The id `machine.forward` returned"}},
                "required":["id"],
                "additionalProperties":false
            }),
        )
        .with_output(Some(json!({
            "type":"object",
            "properties":{"removed":{"type":"boolean"}},
            "required":["removed"],
            "additionalProperties":false
        })))
    }

    async fn execute(&self, input: Value, _: ToolContext) -> Result<ToolResult, ToolError> {
        let id = input.get("id").and_then(Value::as_str).ok_or_else(|| {
            ToolError::new("Invalid machine.unforward input: id must be a string")
        })?;
        let removed = self.machines.unforward(id).await;
        Ok(ToolResult::default().with_output(json!({"removed": removed})))
    }
}

struct MachineCopyTool {
    machines: Arc<Machines>,
    move_file: bool,
}

impl MachineCopyTool {
    fn new(machines: Arc<Machines>, move_file: bool) -> Self {
        Self {
            machines,
            move_file,
        }
    }
}

#[derive(Debug)]
struct MachineFile {
    machine: String,
    absolute: String,
    resource: String,
    external: Option<String>,
}

#[derive(serde::Deserialize)]
struct FileInput {
    from: String,
    to: String,
}

#[async_trait]
impl Tool for MachineCopyTool {
    fn name(&self) -> &str {
        if self.move_file { "move" } else { "copy" }
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::codemode(NAMESPACE)
    }

    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        let description = if self.move_file {
            "Move one file from one machine to another, directly between the two machines: the source is removed once the copy is written. Only single files, not directories."
        } else {
            "Copy one file from one machine to another, directly between the two machines. Only single files, not directories."
        };
        ToolDefinition::new(
            format!("machine_{}", self.name()),
            description,
            json!({
                "type":"object",
                "properties":{
                    "from":{"type":"string","description":"The file, as a machine path such as `gpu:~/data.bin`"},
                    "to":{"type":"string","description":"Where it goes, on another machine, such as `pro:/srv/data.bin`. Its directory must exist; a file there is replaced."}
                },
                "required":["from","to"],"additionalProperties":false
            }),
        ).with_output(Some(json!({
            "type":"object","properties":{"from":{"type":"string"},"to":{"type":"string"}},
            "required":["from","to"],"additionalProperties":false
        })))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: FileInput = serde_json::from_value(input).map_err(|error| {
            ToolError::new(format!("Invalid machine.{} input: {error}", self.name()))
        })?;
        let failure = format!("Unable to {} {} to {}", self.name(), input.from, input.to);
        let current = ctx
            .host
            .session_cwd(&ctx.session_id)
            .await
            .map_err(|error| ToolError::new(format!("{failure}: {error}")))?;
        let from = resolve_machine_file(&self.machines, current.as_ref(), &input.from)
            .map_err(|error| ToolError::new(format!("{failure}: {error}")))?;
        let to = resolve_machine_file(&self.machines, current.as_ref(), &input.to)
            .map_err(|error| ToolError::new(format!("{failure}: {error}")))?;
        if from.is_none() || to.is_none() {
            return Err(ToolError::new(
                "Both paths must be on machines, such as `gpu:~/file`.",
            ));
        }
        let from = from.unwrap();
        let to = to.unwrap();

        let mut external = Vec::new();
        for file in [&from, &to] {
            if let Some(resource) = &file.external
                && !external.contains(resource)
            {
                external.push(resource.clone());
            }
        }
        if !external.is_empty() {
            let save = external.clone();
            ctx.host
                .ask_permission(ctx.permission("external_directory", external, Some(save), None))
                .await
                .map_err(|error| error.into_tool_error(&failure))?;
        }
        ctx.host
            .ask_permission(ctx.permission(
                "read",
                vec![from.resource.clone()],
                Some(vec![format!("{}:*", from.machine)]),
                None,
            ))
            .await
            .map_err(|error| error.into_tool_error(&failure))?;
        ctx.host
            .ask_permission(ctx.permission(
                "edit",
                vec![to.resource.clone()],
                Some(vec![format!("{}:*", to.machine)]),
                None,
            ))
            .await
            .map_err(|error| error.into_tool_error(&failure))?;
        if self.move_file {
            ctx.host
                .ask_permission(ctx.permission(
                    "edit",
                    vec![from.resource.clone()],
                    Some(vec![format!("{}:*", from.machine)]),
                    None,
                ))
                .await
                .map_err(|error| error.into_tool_error(&failure))?;
        }

        self.machines
            .copy(&from.machine, &from.absolute, &to.machine, &to.absolute)
            .await
            .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
        if self.move_file {
            let driver = self
                .machines
                .get(&from.machine)
                .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
            driver
                .remove(&from.absolute)
                .await
                .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
        }
        let output = json!({"from":from.resource,"to":to.resource});
        Ok(ToolResult::text(format!(
            "{} {} to {}.",
            if self.move_file { "Moved" } else { "Copied" },
            from.resource,
            to.resource
        ))
        .with_output(output))
    }
}

fn resolve_machine_file(
    machines: &Machines,
    current: Option<&oc_tools::host::SessionCwdInfo>,
    input: &str,
) -> Result<Option<MachineFile>, String> {
    let (machine, raw) = match input.split_once(':') {
        Some(("local", _)) => return Ok(None),
        Some((prefix, rest))
            if prefix.len() > 1
                && prefix
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                && machines.get(prefix).is_ok() =>
        {
            if !(rest.starts_with('/') || rest.starts_with('~')) {
                return Err(format!(
                    "Machine paths must be absolute or start with ~/: write {prefix}:/… or {prefix}:~/…"
                ));
            }
            (Some(prefix), rest)
        }
        _ => (None, input),
    };
    let machine = machine.or_else(|| {
        current
            .filter(|cwd| cwd.environment_id != "local")
            .map(|cwd| cwd.environment_id.as_str())
    });
    let Some(machine) = machine else {
        return Ok(None);
    };
    let driver = machines.get(machine).map_err(|error| error.to_string())?;
    let hello = driver.hello();
    let current_base = current
        .filter(|cwd| cwd.environment_id == machine)
        .map(|cwd| cwd.absolute.as_str());
    let absolute = if raw == "~" {
        hello
            .as_ref()
            .map(|hello| hello.home.clone())
            .ok_or_else(|| format!("Machine {machine} is offline."))?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        let home = hello
            .as_ref()
            .map(|hello| hello.home.as_str())
            .ok_or_else(|| format!("Machine {machine} is offline."))?;
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else if raw.starts_with('/') {
        raw.to_string()
    } else if raw.starts_with('~') {
        return Err(format!(
            "Machine paths must be absolute or start with ~/: write {machine}:/… or {machine}:~/…"
        ));
    } else {
        let base = current_base
            .or_else(|| hello.as_ref().map(|hello| hello.home.as_str()))
            .ok_or_else(|| format!("Machine {machine} is offline."))?;
        format!("{}/{}", base.trim_end_matches('/'), raw)
    };
    let absolute = normalize_posix(&absolute);
    if !absolute.starts_with('/') || absolute.starts_with("//") {
        return Err(format!("Invalid machine path: {input}"));
    }
    let resource = format!("{machine}:{absolute}");
    let in_current = current
        .filter(|cwd| cwd.environment_id == machine)
        .is_some_and(|cwd| {
            absolute == cwd.absolute
                || absolute.starts_with(&format!("{}/", cwd.absolute.trim_end_matches('/')))
        });
    let external = (!in_current).then(|| {
        format!(
            "{machine}:{}",
            Path::new(&absolute)
                .parent()
                .unwrap_or(Path::new("/"))
                .join("*")
                .display()
        )
    });
    Ok(Some(MachineFile {
        machine: machine.to_string(),
        absolute,
        resource,
        external,
    }))
}

fn normalize_posix(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            value => parts.push(value),
        }
    }
    format!("/{}", parts.join("/"))
}

fn port_map_schema() -> Value {
    let port = json!({
        "type":"object",
        "properties":{
            "machine":{"type":"string"},
            "port":{"type":"integer","minimum":1,"maximum":65535}
        },
        "required":["machine","port"],
        "additionalProperties":false
    });
    let mut from = port.clone();
    from["description"] = Value::String("The machine and loopback port to listen on".into());
    let mut to = port;
    to["description"] =
        Value::String("The machine and loopback port each connection reaches".into());
    json!({
        "type":"object",
        "properties":{"from":from,"to":to},
        "required":["from","to"],
        "additionalProperties":false
    })
}

fn parse_port_map(input: &Value) -> Result<(String, u16, String, u16), ToolError> {
    fn endpoint(value: &Value) -> Result<(String, u16), ToolError> {
        let machine = value
            .get("machine")
            .and_then(Value::as_str)
            .filter(|machine| !machine.is_empty())
            .ok_or_else(|| {
                ToolError::new("Invalid machine.forward input: machine must be a string")
            })?;
        let port = value
            .get("port")
            .and_then(Value::as_u64)
            .filter(|port| (1..=u16::MAX as u64).contains(port))
            .ok_or_else(|| {
                ToolError::new("Invalid machine.forward input: port must be between 1 and 65535")
            })?;
        Ok((machine.to_string(), port as u16))
    }

    let (from_machine, from_port) = endpoint(&input["from"])?;
    let (to_machine, to_port) = endpoint(&input["to"])?;
    Ok((from_machine, from_port, to_machine, to_port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_tools::tool::{Tool, effective_name};
    use tokio_util::sync::CancellationToken;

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
        let target = resolve_machine_file(&machines, None, "alpha:/srv/../data/file.bin")
            .unwrap()
            .unwrap();
        assert_eq!(target.absolute, "/data/file.bin");
        assert_eq!(target.resource, "alpha:/data/file.bin");
        assert_eq!(target.external.as_deref(), Some("alpha:/data/*"));
        assert!(resolve_machine_file(&machines, None, "alpha:relative.bin").is_err());
        assert!(resolve_machine_file(&machines, None, "alpha:~/file.bin").is_err());

        let cwd = oc_tools::host::SessionCwdInfo {
            kind: "machine".into(),
            environment_id: "alpha".into(),
            absolute: "/home/alpha/project".into(),
        };
        let target = resolve_machine_file(&machines, Some(&cwd), "child/file.bin")
            .unwrap()
            .unwrap();
        assert_eq!(target.absolute, "/home/alpha/project/child/file.bin");
        assert!(target.external.is_none());
        let target = resolve_machine_file(&machines, Some(&cwd), "../file.bin")
            .unwrap()
            .unwrap();
        assert_eq!(target.external.as_deref(), Some("alpha:/home/alpha/*"));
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

    fn dummy_machines() -> Arc<Machines> {
        let dir = tempfile::tempdir().unwrap();
        let db = oc_storage::Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        Machines::new(db, dir.keep())
    }
}

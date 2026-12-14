//! Model-facing tools for remote machines.

use std::{
    future::Future,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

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
        description: "The other computers this server can work on. See which machines exist and which are connected, to pick one or to run the same thing on several. Use a machine by naming it in a path, such as gpu:~/project, for the file tools or as the shell tool's workdir. Copy or move a file between two machines or between a machine and this server, or map a port on one to a port on another.".into(),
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
    local: bool,
}

struct StagedFile {
    local_path: Option<PathBuf>,
    remote: Option<Arc<dyn EnvironmentDriver>>,
    remote_path: String,
    armed: bool,
}

impl StagedFile {
    fn new(
        local_path: Option<PathBuf>,
        remote: Option<Arc<dyn EnvironmentDriver>>,
        path: String,
    ) -> Self {
        Self {
            local_path,
            remote,
            remote_path: path,
            armed: true,
        }
    }

    fn commit(&mut self) {
        self.armed = false;
    }

    async fn cleanup(&mut self) {
        if let Some(path) = &self.local_path {
            let _ = tokio::fs::remove_file(path).await;
        } else if let Some(driver) = &self.remote {
            let _ = driver.remove(&self.remote_path).await;
        }
        self.armed = false;
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let local_path = self.local_path.clone();
        let remote = self.remote.clone();
        let remote_path = self.remote_path.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(path) = local_path {
                    let _ = tokio::fs::remove_file(path).await;
                } else if let Some(driver) = remote {
                    let _ = driver.remove(&remote_path).await;
                }
            });
        }
    }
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
            "Move one file from a machine to another machine or this server: the source is removed once the copy is written. Only single files, not directories."
        } else {
            "Copy one file between machines or between a machine and this server. Only single files, not directories."
        };
        ToolDefinition::new(
            format!("machine_{}", self.name()),
            description,
            json!({
                "type":"object",
                "properties":{
                    "from":{"type":"string","description":"The file, as a machine path such as `gpu:~/data.bin`, or a path on this server such as `/tmp/data.bin`."},
                    "to":{"type":"string","description":"Where it goes, on a machine such as `pro:/srv/data.bin`, or on this server such as `/tmp/data.bin` (or `local:~/data.bin`). Its directory must exist; a file there is replaced."}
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
        let from = resolve_machine_file(
            &self.machines,
            current.as_ref(),
            &input.from,
            &ctx.global.home,
            &ctx.worktree,
        )
        .map_err(|error| ToolError::new(format!("{failure}: {error}")))?;
        let to = resolve_machine_file(
            &self.machines,
            current.as_ref(),
            &input.to,
            &ctx.global.home,
            &ctx.worktree,
        )
        .map_err(|error| ToolError::new(format!("{failure}: {error}")))?;
        if from.is_none() && to.is_none() {
            return Err(ToolError::new(
                "At least one path must be on a machine, such as `gpu:~/file`.",
            ));
        }
        let from = from.expect("both checked Some above");
        let to = to.expect("both checked Some above");
        if from.machine == to.machine {
            return Err(ToolError::new(
                "Source and destination must be on different machines (or one on this server); use the shell tool to copy or move files within one machine.",
            ));
        }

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
                Some(vec![if from.local {
                    from.resource.clone()
                } else {
                    format!("{}:*", from.machine)
                }]),
                None,
            ))
            .await
            .map_err(|error| error.into_tool_error(&failure))?;
        ctx.host
            .ask_permission(ctx.permission(
                "edit",
                vec![to.resource.clone()],
                Some(vec![if to.local {
                    to.resource.clone()
                } else {
                    format!("{}:*", to.machine)
                }]),
                None,
            ))
            .await
            .map_err(|error| error.into_tool_error(&failure))?;
        if self.move_file {
            ctx.host
                .ask_permission(ctx.permission(
                    "edit",
                    vec![from.resource.clone()],
                    Some(vec![if from.local {
                        from.resource.clone()
                    } else {
                        format!("{}:*", from.machine)
                    }]),
                    None,
                ))
                .await
                .map_err(|error| error.into_tool_error(&failure))?;
        }

        if !from.local && !to.local {
            self.machines
                .copy(&from.machine, &from.absolute, &to.machine, &to.absolute)
                .await
                .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
        } else {
            relay_copy(&self.machines, &from, &to)
                .await
                .map_err(|error| ToolError::caused_by(&failure, error))?;
        }
        if self.move_file {
            if from.local {
                tokio::fs::remove_file(&from.absolute)
                    .await
                    .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
            } else {
                let driver = self
                    .machines
                    .get(&from.machine)
                    .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
                driver
                    .remove(&from.absolute)
                    .await
                    .map_err(|error| ToolError::caused_by(&failure, error.to_string()))?;
            }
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
    home: &Path,
    worktree: &Path,
) -> Result<Option<MachineFile>, String> {
    let (machine, raw) = match input.split_once(':') {
        Some(("local", rest)) => (Some("local"), rest),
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
    if machine == Some("local")
        || (machine.is_none() && current.is_none_or(|cwd| cwd.environment_id == "local"))
    {
        let base = current
            .filter(|cwd| cwd.environment_id == "local")
            .map(|cwd| PathBuf::from(&cwd.absolute))
            .unwrap_or_else(|| worktree.to_path_buf());
        let mut path = if raw == "~" {
            home.to_path_buf()
        } else if let Some(rest) = raw.strip_prefix("~/") {
            home.join(rest)
        } else {
            let path = PathBuf::from(raw);
            if path.is_absolute() {
                path
            } else {
                base.join(path)
            }
        };
        path = normalize_local(&path);
        if !path.is_absolute() {
            return Err(format!("Invalid local path: {input}"));
        }
        let absolute = path.to_string_lossy().into_owned();
        let resource = format!("local:{absolute}");
        let in_current = current
            .filter(|cwd| cwd.environment_id == "local")
            .is_some_and(|cwd| path.starts_with(&cwd.absolute));
        let external = (!in_current).then(|| {
            let parent = path.parent().unwrap_or(Path::new("/"));
            format!(
                "local:{}{}*",
                parent.display(),
                if parent == Path::new("/") { "" } else { "/" }
            )
        });
        return Ok(Some(MachineFile {
            machine: "local".into(),
            absolute,
            resource,
            external,
            local: true,
        }));
    }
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
        local: false,
    }))
}

fn normalize_local(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

async fn relay_copy(
    machines: &Machines,
    from: &MachineFile,
    to: &MachineFile,
) -> Result<(), String> {
    let source = if from.local {
        None
    } else {
        let driver: Arc<dyn EnvironmentDriver> =
            machines.get(&from.machine).map_err(|e| e.to_string())?;
        Some(driver)
    };
    let target = if to.local {
        None
    } else {
        let driver: Arc<dyn EnvironmentDriver> =
            machines.get(&to.machine).map_err(|e| e.to_string())?;
        Some(driver)
    };
    let chunk_size = machines
        .transfer_chunk_bytes(
            (!from.local).then_some(from.machine.as_str()),
            (!to.local).then_some(to.machine.as_str()),
        )
        .max(1);
    let target_machine = (!to.local).then_some(to.machine.as_str());
    relay_copy_stream(from, to, source, target, chunk_size, || async {
        if let Some(machine) = target_machine {
            let permit = machines
                .bulk_write_permit(None, Some(machine))
                .await
                .map_err(|error| error.to_string())?;
            drop(permit);
        }
        Ok(())
    })
    .await
}

async fn relay_copy_stream<F, Fut>(
    from: &MachineFile,
    to: &MachineFile,
    source: Option<Arc<dyn EnvironmentDriver>>,
    target: Option<Arc<dyn EnvironmentDriver>>,
    chunk_size: usize,
    mut gate_write: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let source_size = if let Some(driver) = &source {
        let info = driver
            .stat(&from.absolute)
            .await
            .map_err(|e| e.to_string())?;
        if info.kind != crate::environment::FileType::File {
            return Err(format!("Source {} is not a file.", from.resource));
        }
        info.size
    } else {
        let info = tokio::fs::metadata(&from.absolute)
            .await
            .map_err(|e| e.to_string())?;
        if !info.is_file() {
            return Err(format!("Source {} is not a file.", from.resource));
        }
        info.len()
    };
    if let Some(driver) = &target {
        let parent = Path::new(&to.absolute).parent().unwrap_or(Path::new("/"));
        let info = driver
            .stat(&parent.to_string_lossy())
            .await
            .map_err(|e| e.to_string())?;
        if info.kind != crate::environment::FileType::Directory {
            return Err(format!(
                "Destination directory for {} does not exist.",
                to.resource
            ));
        }
        match driver.stat(&to.absolute).await {
            Ok(info) if info.kind == crate::environment::FileType::Directory => {
                return Err(format!(
                    "Destination {} is a directory, not a file.",
                    to.resource
                ));
            }
            Ok(_) => {}
            Err(crate::environment::EnvironmentError::NotFound { .. }) => {}
            Err(error) => return Err(error.to_string()),
        }
    } else {
        let parent = Path::new(&to.absolute).parent().unwrap_or(Path::new("/"));
        if !tokio::fs::metadata(parent)
            .await
            .map_err(|e| e.to_string())?
            .is_dir()
        {
            return Err(format!(
                "Destination directory for {} does not exist.",
                to.resource
            ));
        }
        match tokio::fs::metadata(&to.absolute).await {
            Ok(metadata) if metadata.is_dir() => {
                return Err(format!(
                    "Destination {} is a directory, not a file.",
                    to.resource
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let temp = if to.local {
        let parent = Path::new(&to.absolute).parent().unwrap_or(Path::new("/"));
        parent
            .join(format!(".opencode-copy-{}.tmp", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .into_owned()
    } else {
        let parent = Path::new(&to.absolute).parent().unwrap_or(Path::new("/"));
        format!(
            "{}/.opencode-copy-{}.tmp",
            parent.to_string_lossy().trim_end_matches('/'),
            uuid::Uuid::new_v4()
        )
    };
    let mut local_file = if to.local {
        Some(
            tokio::fs::File::create(&temp)
                .await
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let mut staged = StagedFile::new(
        to.local.then(|| PathBuf::from(&temp)),
        target.clone(),
        temp.clone(),
    );
    let mut written = false;
    let result = async {
        let mut offset = 0u64;
        while offset < source_size {
            let length = chunk_size.min((source_size - offset) as usize);
            let bytes = if let Some(driver) = &source {
                driver
                    .read(
                        &from.absolute,
                        Some(crate::environment::ReadRange {
                            offset,
                            length: length as u64,
                        }),
                    )
                    .await
                    .map_err(|e| e.to_string())?
                    .1
            } else {
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                let mut file = tokio::fs::File::open(&from.absolute)
                    .await
                    .map_err(|e| e.to_string())?;
                file.seek(std::io::SeekFrom::Start(offset))
                    .await
                    .map_err(|e| e.to_string())?;
                let mut bytes = vec![0; length];
                let n = file.read(&mut bytes).await.map_err(|e| e.to_string())?;
                bytes.truncate(n);
                bytes
            };
            if bytes.is_empty() {
                return Err(format!(
                    "Source {} changed while it was being read.",
                    from.resource
                ));
            }
            if let Some(file) = &mut local_file {
                use tokio::io::AsyncWriteExt;
                file.write_all(&bytes).await.map_err(|e| e.to_string())?;
            } else if let Some(driver) = &target {
                gate_write().await?;
                if written {
                    driver
                        .append(&temp, &bytes)
                        .await
                        .map_err(|e| e.to_string())?;
                } else {
                    driver
                        .write(&temp, &bytes)
                        .await
                        .map_err(|e| e.to_string())?;
                    written = true;
                }
            }
            offset += bytes.len() as u64;
        }
        if let Some(file) = &mut local_file {
            use tokio::io::AsyncWriteExt;
            file.flush().await.map_err(|e| e.to_string())?;
            drop(local_file.take());
            tokio::fs::rename(&temp, &to.absolute)
                .await
                .map_err(|e| e.to_string())?;
            staged.commit();
        } else if let Some(driver) = &target {
            if !written {
                driver.write(&temp, &[]).await.map_err(|e| e.to_string())?;
            }
            driver
                .move_file(&temp, &to.absolute)
                .await
                .map_err(|e| e.to_string())?;
            staged.commit();
        }
        Ok::<_, String>(())
    }
    .await;
    if result.is_err() {
        staged.cleanup().await;
    }
    result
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
mod tests;

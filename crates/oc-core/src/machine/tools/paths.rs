//! Machine-file path resolution for the machine copy/move tools (split from
//! `tools` for size): splitting `<machine>:<path>` resources, expanding `~`,
//! and normalising local/remote paths.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use super::{MachineFile, Machines, StagedFile};
use crate::environment::EnvironmentDriver;

pub(super) fn resolve_machine_file(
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
        let parent = absolute
            .rsplit_once('/')
            .map(|(parent, _)| parent)
            .unwrap_or("");
        format!(
            "{machine}:{}*",
            if parent.is_empty() {
                "/".to_string()
            } else {
                format!("{parent}/")
            }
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

pub(super) async fn relay_copy(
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

pub(super) async fn relay_copy_stream<F, Fut>(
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

pub(super) fn normalize_posix(path: &str) -> String {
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

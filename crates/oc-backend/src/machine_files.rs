//! `experimental.machine.file.*`: machine and workspace paths, their environment, and the errors
//! the file API serves (`packages/server/src/handlers/machine.ts`, `EnvironmentPath`).

use std::sync::Arc;

use axum::http::StatusCode;
use oc_core::environment::{DirEntry, EnvironmentDriver, EnvironmentError, FileType, ReadRange};
use oc_core::machine::is_valid_machine_name;
use oc_core::workspace::is_workspace_id;
use oc_server::ApiError;
use serde_json::json;

/// A machine or workspace path resolved to its environment and absolute path there.
pub struct Located {
    /// The machine name or workspace ID.
    pub environment: String,
    pub driver: Arc<dyn EnvironmentDriver>,
    /// The absolute path by that environment's rules (backslashes on Windows).
    pub absolute: String,
    pub windows: bool,
    pub home: Option<String>,
}

/// `EnvironmentPath.parse`: a machine name or workspace ID, a colon, and a path.
pub fn split(text: &str) -> Option<(String, String)> {
    if text.contains('\u{0}') {
        return None;
    }
    let (environment, path) = text.split_once(':')?;
    if environment.is_empty()
        || path.is_empty()
        || !(is_workspace_id(environment) || is_valid_machine_name(environment))
    {
        return None;
    }
    Some((environment.to_string(), path.to_string()))
}

pub fn not_a_machine_path(text: &str) -> ApiError {
    ApiError::invalid_request(format!(
        "Not a machine path: {}. Write <machine>:/… or <machine>:~/…",
        quoted(text)
    ))
    .with_field("path")
}

pub fn machine_not_found(environment: &str, message: impl Into<String>) -> ApiError {
    ApiError::Typed {
        status: StatusCode::NOT_FOUND,
        body: json!({
            "_tag": "MachineNotFoundError",
            "machine": environment,
            "message": message.into(),
        }),
    }
}

pub fn offline(environment: &str) -> ApiError {
    ApiError::service_unavailable(
        format!("machine {environment} is offline"),
        Some(environment.to_string()),
    )
}

/// Resolve a machine or workspace path the way the handler's `locate` does.
pub async fn locate(
    machines: &oc_core::machine::Machines,
    workspaces: &Arc<oc_core::workspace::Workspaces>,
    text: &str,
) -> Result<Located, ApiError> {
    let Some((environment, written)) = split(text) else {
        return Err(not_a_machine_path(text));
    };
    let workspace = is_workspace_id(&environment);
    let (driver, home, windows): (Arc<dyn EnvironmentDriver>, Option<String>, bool) = if workspace {
        if !workspaces.exists(&environment) {
            return Err(machine_not_found(
                &environment,
                format!("Workspace {} not found", environment),
            ));
        }
        // Workspace drivers can expose Windows paths even when the environment is a
        // workspace ID rather than a registered machine. Select path syntax from
        // the explicit drive prefix; do not accept UNC/device paths.
        let bytes = written.as_bytes();
        let windows_path = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        (workspaces.driver_for(&environment), None, windows_path)
    } else {
        let machine = machines.get(&environment).map_err(|_| {
            machine_not_found(&environment, format!("Machine {} not found", environment))
        })?;
        let Some(hello) = machine.hello() else {
            return Err(offline(&environment));
        };
        let windows = hello.os == "windows";
        (
            machine as Arc<dyn EnvironmentDriver>,
            Some(hello.home),
            windows,
        )
    };
    let home = home.as_deref().filter(|home| !home.is_empty());
    let tilde =
        written == "~" || written.starts_with("~/") || (windows && written.starts_with("~\\"));
    let rooted = match (tilde, home) {
        (true, Some(home)) => join(home, written[1..].trim_start_matches(['/', '\\']), windows),
        _ => written.clone(),
    };
    if windows && (rooted.starts_with("\\\\") || rooted.starts_with("//")) {
        return Err(ApiError::invalid_request(format!(
            "Windows network shares and device paths are not read on machines: {}. Write {environment}:C:\\… or {environment}:~/…",
            quoted(text)
        ))
        .with_field("path"));
    }
    if windows {
        let bytes = rooted.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        if !drive {
            return Err(not_absolute(text, &environment, true));
        }
    } else if !rooted.starts_with('/') {
        return Err(not_absolute(text, &environment, false));
    }
    let absolute = normalize(&rooted, windows);
    Ok(Located {
        environment,
        driver,
        absolute,
        windows,
        home: home.map(str::to_string),
    })
}

fn not_absolute(text: &str, environment: &str, windows: bool) -> ApiError {
    let hint = if windows {
        format!("Write {environment}:C:\\… or {environment}:~/…")
    } else {
        format!("Write {environment}:/… or {environment}:~/…")
    };
    ApiError::invalid_request(format!("Path {} is not absolute. {hint}", quoted(text)))
        .with_field("path")
}

/// Join a directory and a name with the environment's separator.
pub fn join(directory: &str, name: &str, windows: bool) -> String {
    let separator = if windows { '\\' } else { '/' };
    if directory.ends_with(['/', '\\']) {
        format!("{directory}{name}")
    } else {
        format!("{directory}{separator}{name}")
    }
}

pub fn normalize(path: &str, windows: bool) -> String {
    if windows {
        let path = path.replace('/', "\\");
        let mut parts = path.split('\\');
        let drive = parts.next().unwrap_or_default();
        let mut rest: Vec<&str> = Vec::new();
        for part in parts {
            match part {
                "" | "." => {}
                ".." => {
                    rest.pop();
                }
                value => rest.push(value),
            }
        }
        if rest.is_empty() {
            format!("{drive}\\")
        } else {
            format!("{drive}\\{}", rest.join("\\"))
        }
    } else {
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
}

/// The base name of an absolute path.
pub fn basename(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// `EnvironmentPath.resource`: the machine path as the API writes it (forward slashes on Windows).
pub fn resource(environment: &str, absolute: &str, windows: bool) -> String {
    let absolute = if windows {
        absolute.replace('\\', "/")
    } else {
        absolute.to_string()
    };
    format!("{environment}:{absolute}")
}

/// `fileErrors`: a machine's or workspace's file failure as the API's typed error.
pub fn env_error(located: &Located, text: &str, kind: &str, error: EnvironmentError) -> ApiError {
    match error {
        EnvironmentError::NotFound { .. } | EnvironmentError::WrongKind { .. } => {
            ApiError::file_not_found_message(text, format!("{kind} not found: {text}"))
        }
        EnvironmentError::SpawnFailed { message } => ApiError::defect(message),
        EnvironmentError::Failed { message, .. } => {
            if message.contains("not sent") || message.contains("offline") {
                return offline(&located.environment);
            }
            let message = format!("{} could not serve {text}: {message}", located.environment);
            if message.to_ascii_lowercase().contains("eacces")
                || message.to_ascii_lowercase().contains("eperm")
                || message.to_ascii_lowercase().contains("permission denied")
                || message.to_ascii_lowercase().contains("access is denied")
            {
                ApiError::forbidden(message)
            } else {
                ApiError::conflict(message, Some(text.to_string()))
            }
        }
    }
}

/// `file.list` resolves symlinks to the kind they point at; a dangling or refused link is left out.
pub async fn resolve_entry(located: &Located, entry: &DirEntry) -> Option<FileType> {
    if entry.kind != FileType::Symlink {
        return Some(entry.kind);
    }
    let path = join(&located.absolute, &entry.name, located.windows);
    match located
        .driver
        .read(
            &path,
            Some(ReadRange {
                offset: 0,
                length: 0,
            }),
        )
        .await
    {
        Ok((info, _)) => Some(info.kind),
        Err(EnvironmentError::WrongKind { actual, .. }) => Some(actual),
        Err(_) => None,
    }
}

fn quoted(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;

    const WORKSPACE: &str = "wrk_0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_machine_and_workspace_paths() {
        assert_eq!(
            split("alpha:/tmp/a").unwrap(),
            ("alpha".into(), "/tmp/a".into())
        );
        assert_eq!(split("alpha:~/a").unwrap(), ("alpha".into(), "~/a".into()));
        assert_eq!(
            split(&format!("{WORKSPACE}:/srv/x")).unwrap(),
            (WORKSPACE.into(), "/srv/x".into())
        );
        assert!(split("alpha").is_none());
        assert!(split("alpha:").is_none());
        assert!(split(":/x").is_none());
        assert!(split("Bad Name:/x").is_none());
        assert!(split("alpha:/x\0y").is_none());
    }

    #[test]
    fn normalizes_and_joins() {
        assert_eq!(normalize("//a/./b/../c//", false), "/a/c");
        assert_eq!(normalize("C:\\a\\.\\b\\..\\c", true), "C:\\a\\c");
        assert_eq!(normalize("C:\\", true), "C:\\");
        assert_eq!(join("/a", "b", false), "/a/b");
        assert_eq!(join("/a/", "b", false), "/a/b");
        assert_eq!(join("C:\\a", "b", true), "C:\\a\\b");
        assert_eq!(basename("/a/b.txt"), "b.txt");
        assert_eq!(basename("C:\\a\\b.txt"), "b.txt");
        assert_eq!(resource("alpha", "/a/b", false), "alpha:/a/b");
        assert_eq!(resource("alpha", "C:\\a\\b", true), "alpha:C:/a/b");
    }
}

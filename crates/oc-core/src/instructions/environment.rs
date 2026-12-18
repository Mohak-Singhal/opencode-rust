//! Built-in date, environment and working-directory instruction sources.

use serde_json::Value;

use super::{File, Read, Source};

// ---------- built-in sources ----------

pub fn js_date_string(now: chrono::DateTime<chrono::Local>) -> String {
    now.format("%a %b %d %Y").to_string()
}

pub fn date_source() -> Source {
    Source::new(
        "core/date",
        Read::Value(Value::String(js_date_string(chrono::Local::now()))),
        |v| Some(format!("Today's date: {}", v.as_str()?)),
        |_, v| Some(format!("Today's date is now: {}", v.as_str()?)),
        None,
    )
}

pub fn js_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwdDescription {
    /// Model-facing cwd path (`/local/path` or `machine:/remote/path`).
    pub path: String,
    /// Paired/sandbox environment id; absent for the server host.
    pub machine: Option<String>,
}

pub fn environment_source(
    directory: &str,
    project_directory: &str,
    is_git: bool,
    tmp: &str,
) -> Source {
    environment_source_with_cwd(directory, project_directory, is_git, tmp, None)
}

/// `builtins.environment(cwd, local)`: paired cwds must not claim this server's repository or platform.
pub fn environment_source_with_cwd(
    directory: &str,
    project_directory: &str,
    is_git: bool,
    _tmp: &str,
    cwd: Option<&CwdDescription>,
) -> Source {
    let mut lines = vec!["<env>".to_string()];
    match cwd {
        None => {
            lines.extend([
                format!("  Working directory: {directory}"),
                format!("  Workspace root folder: {project_directory}"),
                format!(
                    "  Is directory a git repo: {}",
                    if is_git { "yes" } else { "no" }
                ),
                format!("  Platform: {}", js_platform()),
            ]);
        }
        Some(cwd) if cwd.machine.is_none() && cwd.path == directory => {
            lines.extend([
                format!("  Working directory: {directory}"),
                format!("  Workspace root folder: {project_directory}"),
                format!(
                    "  Is directory a git repo: {}",
                    if is_git { "yes" } else { "no" }
                ),
                format!("  Platform: {}", js_platform()),
            ]);
        }
        Some(cwd) if cwd.machine.is_some() => {
            let machine = cwd
                .machine
                .as_deref()
                .expect("match guard checked machine is Some");
            lines.extend([
                format!("  Working directory: {}", cwd.path),
                format!("  Machine: {machine}"),
                format!("  Commands and relative paths run on {machine}, not on this server."),
            ]);
        }
        Some(cwd) => {
            lines.extend([
                format!("  Working directory: {}", cwd.path),
                format!("  Platform: {}", js_platform()),
            ]);
        }
    }
    lines.push("</env>".into());
    let env = lines.join("\n");
    Source::new(
        "core/environment",
        Read::Value(Value::String(env)),
        |v| {
            Some(format!(
                "Here is some useful information about the environment you are running in:\n{}",
                v.as_str()?
            ))
        },
        |_, v| {
            Some(format!(
                "The environment you are running in is now:\n{}",
                v.as_str()?
            ))
        },
        None,
    )
}

fn prefer_temporary(path: &str) -> String {
    format!(
        "Prefer {path} over generic system temporary directories such as /tmp; it is pre-created and approved for external access."
    )
}

/// Separate `core/temp-dir` instruction source (v2.6.3 #72317).
pub fn temp_dir_source(tmp: &str, cwd: Option<&CwdDescription>) -> Source {
    let read = if cwd.is_some_and(|c| c.machine.is_some()) {
        Read::Removed
    } else {
        Read::Value(Value::String(tmp.to_string()))
    };
    Source {
        key: "core/temp-dir".into(),
        read,
        initial: Box::new(|v| Some(prefer_temporary(v.as_str()?))),
        changed: Box::new(|_, v| Some(prefer_temporary(v.as_str()?))),
        removed: Box::new(|v| {
            Some(format!(
                "The server temporary directory {} no longer applies while running on another machine.",
                v.as_str()?
            ))
        }),
    }
}

const CWD_INSTRUCTIONS_MAX_BYTES: u64 = 512 * 1024;

/// `SessionCwdInstructions.load` for the host filesystem. Remote environments remain unavailable until their
/// machine file driver is present, preserving a previously stored value instead of silently dropping it.
pub fn cwd_instructions_source(
    cwd: Option<&CwdDescription>,
    location_directory: &std::path::Path,
    project_directory: &std::path::Path,
    project_enabled: bool,
    claude: bool,
    had_stored: bool,
) -> Source {
    let read = (|| {
        let cwd = cwd?;
        if !project_enabled {
            return Some(Read::Removed);
        }
        if cwd.machine.is_some() {
            return Some(if had_stored {
                Read::Unavailable
            } else {
                Read::Removed
            });
        }
        let absolute = std::path::Path::new(&cwd.path);
        let location = oc_util::fs::canonicalize(location_directory)
            .unwrap_or_else(|_| location_directory.to_path_buf());
        let project = oc_util::fs::canonicalize(project_directory)
            .unwrap_or_else(|_| project_directory.to_path_buf());
        let absolute_resolved =
            oc_util::fs::canonicalize(absolute).unwrap_or_else(|_| absolute.to_path_buf());
        // Normal project discovery already loads the location itself and local ancestors up to the project root.
        if absolute_resolved == location
            || (absolute_resolved.starts_with(&project) && location.starts_with(&absolute_resolved))
        {
            return Some(Read::Removed);
        }
        for name in oc_tools::tools::read::instruction_filenames(claude) {
            let target = absolute.join(name);
            let file = match std::fs::File::open(&target) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    return Some(if had_stored {
                        Read::Unavailable
                    } else {
                        Read::Removed
                    });
                }
            };
            let size = file.metadata().ok().map(|m| m.len());
            if size.is_some_and(|size| size > CWD_INSTRUCTIONS_MAX_BYTES) {
                continue;
            }
            let mut bytes = Vec::new();
            let mut limited = std::io::Read::take(file, CWD_INSTRUCTIONS_MAX_BYTES + 1);
            if std::io::Read::read_to_end(&mut limited, &mut bytes).is_err() {
                return Some(if had_stored {
                    Read::Unavailable
                } else {
                    Read::Removed
                });
            }
            if bytes.len() as u64 > CWD_INSTRUCTIONS_MAX_BYTES {
                continue;
            }
            let file = File {
                path: target.display().to_string(),
                content: String::from_utf8_lossy(&bytes).into_owned(),
            };
            return Some(Read::Value(
                serde_json::to_value(file).expect("cwd instruction file"),
            ));
        }
        Some(Read::Removed)
    })()
    .unwrap_or(Read::Removed);
    let decode = |v: &Value| serde_json::from_value::<File>(v.clone()).ok();
    Source {
        key: "core/cwd-instructions".into(),
        read,
        initial: Box::new(move |v| {
            decode(v).map(|f| format!("Instructions from: {}\n{}", f.path, f.content))
        }),
        changed: Box::new(move |_, v| {
            decode(v).map(|f| format!("Instructions from: {}\n{}", f.path, f.content))
        }),
        removed: Box::new(move |_| {
            Some("The previous working directory instructions no longer apply.".into())
        }),
    }
}

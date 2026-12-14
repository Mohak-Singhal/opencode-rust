//! Default shell selection.

use super::*;

/// `ShellSelect.environment(bin)`: `$SHELL` if it resolves to an existing file (absolute) or is
/// found on `PATH` (+ `bin`); otherwise `/bin/zsh` on macOS, `bash` on `PATH`, else `/bin/sh`.
/// On Windows: first of pwsh, powershell, `$COMSPEC || cmd.exe`.
pub fn shell_environment(bin: &Path) -> String {
    let find = |name: &str| -> Option<String> {
        let mut paths: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        paths.push(bin.to_path_buf());
        let joined = std::env::join_paths(paths).ok()?;
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        which::which_in(name, Some(joined), cwd)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    };
    if let Some(shell) = std::env::var("SHELL").ok().filter(|s| !s.is_empty()) {
        if Path::new(&shell).is_absolute() {
            if std::fs::metadata(&shell).is_ok_and(|m| m.is_file()) {
                return shell;
            }
        } else if let Some(found) = find(&shell) {
            return found;
        }
    }
    if cfg!(windows) {
        return find("pwsh")
            .or_else(|| find("powershell"))
            .unwrap_or_else(|| {
                std::env::var("COMSPEC")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "cmd.exe".into())
            });
    }
    if cfg!(target_os = "macos") {
        return "/bin/zsh".into();
    }
    find("bash").unwrap_or_else(|| "/bin/sh".into())
}

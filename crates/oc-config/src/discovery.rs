//! Config source discovery (`core/src/config/discovery.ts`) and the watch plan
//! (`core/src/config/watch.ts`).

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

/// Config file names, lowest priority first within one directory.
pub const NAMES: [&str; 2] = ["opencode.json", "opencode.jsonc"];

/// The managed system configuration directory option (`Config.Options.system`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum System {
    /// `system: false`. The `Default` here so tests and embedders never read the host's managed
    /// config by accident; the server process sets [`System::Platform`] (upstream's default).
    #[default]
    Off,
    /// The platform directory ([`system_directory`]) plus, on macOS, MDM managed preferences.
    Platform,
    /// A custom directory (`system: "<path>"`); it replaces platform discovery and skips MDM preferences.
    Path(PathBuf),
}

/// `Config.Options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// `Some(false)` skips the upward project walk entirely.
    pub project: Option<bool>,
    /// `Some(false)` skips the system and global config dirs, `~/.claude` and `~/.agents`.
    pub global: Option<bool>,
    /// Managed system configuration.
    pub system: System,
    /// `Some(false)` skips `~/.claude` and project `.claude` dirs.
    pub claude: Option<bool>,
    /// Explicit config file (`OPENCODE_CONFIG`), resolved against the process cwd.
    pub file: Option<String>,
    /// Inline JSONC (`OPENCODE_CONFIG_CONTENT`).
    pub content: Option<String>,
}

fn truthy(v: Option<String>) -> bool {
    v.is_some_and(|v| v == "1" || v.to_lowercase() == "true")
}

impl Options {
    /// Server-process wiring from the environment (`server-process.ts:121-130`).
    pub fn from_env() -> Options {
        let project_disable = std::env::var("OPENCODE_CONFIG_PROJECT_DISABLE")
            .ok()
            .or_else(|| std::env::var("OPENCODE_DISABLE_PROJECT_CONFIG").ok());
        Options {
            project: Some(!truthy(project_disable)),
            global: None,
            system: System::Platform,
            // .claude is only read for skills, so both flags gate the same roots.
            claude: Some(!claude_disabled()),
            file: std::env::var("OPENCODE_CONFIG").ok(),
            content: std::env::var("OPENCODE_CONFIG_CONTENT").ok(),
        }
    }
}

/// `instructions.claude` (`server-process.ts`, 2.3.1 #64474/#64533): CLAUDE.md stands in where no AGENTS.md exists,
/// and `~/.claude/CLAUDE.md` for a missing global AGENTS.md, unless `OPENCODE_DISABLE_CLAUDE_CODE` or
/// `OPENCODE_DISABLE_CLAUDE_CODE_PROMPT` is truthy.
pub fn instructions_claude() -> bool {
    !(truthy(std::env::var("OPENCODE_DISABLE_CLAUDE_CODE").ok())
        || truthy(std::env::var("OPENCODE_DISABLE_CLAUDE_CODE_PROMPT").ok()))
}

/// `OPENCODE_DISABLE_CLAUDE_CODE` or `OPENCODE_DISABLE_CLAUDE_CODE_SKILLS` truthy.
pub fn claude_disabled() -> bool {
    truthy(std::env::var("OPENCODE_DISABLE_CLAUDE_CODE").ok())
        || truthy(std::env::var("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS").ok())
}

/// `path.win32.parse(dir).root`: the drive or UNC share a Windows directory sits on.
fn windows_root(dir: &str) -> String {
    fn sep(c: char) -> bool {
        c == '\\' || c == '/'
    }
    let mut chars = dir.chars();
    match (chars.next(), chars.next(), chars.next()) {
        (Some(letter), Some(':'), rest) if letter.is_ascii_alphabetic() => match rest {
            Some(c) if sep(c) => format!("{letter}:\\"),
            _ => format!("{letter}:"),
        },
        (Some(a), Some(b), _) if sep(a) && sep(b) => {
            let mut parts = dir.split(sep).filter(|part| !part.is_empty());
            let server = parts.next().unwrap_or("");
            let share = parts.next().unwrap_or("");
            match (server.is_empty(), share.is_empty()) {
                (true, _) => String::new(),
                (false, true) => format!("\\\\{server}\\"),
                (false, false) => format!("\\\\{server}\\{share}\\"),
            }
        }
        _ => String::new(),
    }
}

/// `path.win32.join`: a base already ending in a separator concatenates directly.
fn windows_join(base: &str, rest: &str) -> String {
    if base.is_empty() {
        rest.to_string()
    } else if base.ends_with(['\\', '/']) {
        format!("{base}{rest}")
    } else {
        format!("{base}\\{rest}")
    }
}

/// Windows' own directory read from the kernel, never `%SystemRoot%`/`%windir%`
/// (`ConfigHost.windowsDirectory`, 2.5.1 #69132).
pub fn windows_directory() -> String {
    #[cfg(windows)]
    if let Some(dir) = read_windows_directory() {
        return dir;
    }
    // Without the kernel read (the Node build), assume Windows' default directory
    // rather than trust the environment.
    "C:\\Windows".to_string()
}

#[cfg(windows)]
fn read_windows_directory() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer is valid for `buffer.len()` UTF-16 units; the call only writes into it.
    let length = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if length == 0 || length as usize >= buffer.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..length as usize]))
}

/// The effective user's account name from the user database, never `$USER`
/// (`ConfigHost.userName`, 2.5.1 #69132).
pub fn user_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = vec![0 as libc::c_char; 1024];
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buffer` and `result` outlive the call and are sized as documented.
        let code = unsafe {
            libc::getpwuid_r(
                libc::geteuid(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if code == 0 && !result.is_null() && !entry.pw_name.is_null() {
            // SAFETY: `pw_name` points into `buffer`, a valid NUL-terminated string on success.
            let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) }
                .to_string_lossy()
                .into_owned();
            if !name.is_empty() {
                return Some(name);
            }
        }
        None
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserNameW(buffer: *mut u16, size: *mut u32) -> i32;
        }
        let mut buffer = [0u16; 257];
        let mut length = buffer.len() as u32;
        // SAFETY: `buffer` is valid for `length` UTF-16 units and `length` is a valid size pointer.
        let ok = unsafe { GetUserNameW(buffer.as_mut_ptr(), &mut length) };
        if ok == 0 {
            return None;
        }
        let end = (length as usize).saturating_sub(1).min(buffer.len());
        let name = String::from_utf16_lossy(&buffer[..end]);
        (!name.is_empty()).then_some(name)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// Platform system configuration directory (`/Library/Application Support/opencode`,
/// `/etc/opencode`, `<drive>\\ProgramData\\opencode`), `ConfigDiscovery.systemDirectory`.
pub fn system_directory(platform: &str, windows_directory: &str) -> PathBuf {
    match platform {
        "darwin" | "macos" => PathBuf::from("/Library/Application Support/opencode"),
        // ProgramData on the drive Windows runs from, never `%ProgramData%`: whoever launches
        // OpenCode sets its environment, and managed policy must not follow it (2.5.1 #69132).
        "win32" | "windows" => PathBuf::from(windows_join(
            &windows_root(windows_directory),
            "ProgramData\\opencode",
        )),
        _ => PathBuf::from("/etc/opencode"),
    }
}

/// The current platform's system configuration directory.
pub fn platform_system_directory() -> PathBuf {
    system_directory(std::env::consts::OS, &windows_directory())
}

/// macOS MDM managed preferences plists, most specific first; the first one present wins.
pub fn preference_paths(user: &str) -> [PathBuf; 2] {
    let machine = PathBuf::from("/Library/Managed Preferences/ai.opencode.managed.plist");
    // Anything but one path segment could point the per-user plist outside
    // Managed Preferences (2.5.1 #69173).
    if user.is_empty() || user == "." || user == ".." || user.contains(['/', '\0']) {
        return [machine.clone(), machine];
    }
    [
        Path::new("/Library/Managed Preferences")
            .join(user)
            .join("ai.opencode.managed.plist"),
        machine,
    ]
}

/// Keys macOS and MDM profiles inject into managed preferences that are not OpenCode config.
const PREFERENCE_METADATA: [&str; 6] = [
    "PayloadDisplayName",
    "PayloadIdentifier",
    "PayloadType",
    "PayloadUUID",
    "PayloadVersion",
    "_manualProfile",
];

/// Removes MDM payload metadata from `plutil -convert json` output (`stripPreferenceMetadata`).
pub fn strip_preference_metadata(json: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::Object(mut o)) => {
            o.retain(|k, _| !PREFERENCE_METADATA.contains(&k.as_str()));
            serde_json::Value::Object(o).to_string()
        }
        _ => json.to_string(),
    }
}

/// `OPENCODE_FILEWATCHER_DISABLE` / `OPENCODE_DISABLE_FILEWATCHER` truthy → watcher disabled.
pub fn filewatcher_disabled() -> bool {
    truthy(
        std::env::var("OPENCODE_FILEWATCHER_DISABLE")
            .ok()
            .or_else(|| std::env::var("OPENCODE_DISABLE_FILEWATCHER").ok()),
    )
}

/// A `.opencode` candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectRoot {
    pub path: PathBuf,
    pub present: bool,
}

/// Eligible sources in priority order (farthest → nearest), including paths that may appear later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// The managed system configuration directory (absent when disabled or `global: false`).
    pub system: Option<ProjectRoot>,
    /// macOS MDM managed preferences plist (`ai.opencode.managed`), when one is deployed.
    pub preferences: Option<PathBuf>,
    pub global: Option<PathBuf>,
    pub explicit: Option<PathBuf>,
    pub direct: Vec<PathBuf>,
    pub project: Vec<ProjectRoot>,
    pub claude: Vec<PathBuf>,
    pub agents: Vec<PathBuf>,
}

/// `path.resolve` (lexical, against the process cwd).
pub fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    lexical(&joined)
}

/// Lexical normalization (`.`/`..` removal).
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

/// `FSUtil.resolve`: `path.resolve` then `realpath`, falling back to the unresolved path.
pub fn resolve(path: &Path) -> PathBuf {
    let resolved = absolute(path);
    oc_util::fs::canonicalize(&resolved).unwrap_or(resolved)
}

/// `FSUtil.contains(parent, child)` (lexical).
pub fn contains(parent: &Path, child: &Path) -> bool {
    lexical(child).starts_with(lexical(parent))
}

fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

/// `fs.up({ targets: ["."], start })`: every existing directory from `start` to the root.
pub fn walk_up(start: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current = absolute(start);
    loop {
        if current.exists() {
            out.push(current.clone());
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    out
}

/// `os.userInfo().username`.
fn dedupe(items: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// `ConfigDiscovery.discover`.
///
/// * `global_config` — global config dir `G` (honors `OPENCODE_CONFIG_DIR`);
/// * `home` — `Global.home` (honors `OPENCODE_TEST_HOME`);
/// * `directory` — the location's working directory `D`.
pub fn discover(global_config: &Path, home: &Path, directory: &Path, options: &Options) -> Sources {
    let system = match &options.system {
        System::Off => None,
        System::Path(path) => Some(absolute(path)),
        System::Platform => Some(platform_system_directory()),
    };
    let global_directory = global_config.to_path_buf();
    let global_agents = home.join(".agents");
    let global_claude = home.join(".claude");
    let config_directories: Vec<PathBuf> = system
        .iter()
        .cloned()
        .chain([global_directory.clone()])
        .collect();
    let global_roots: Vec<PathBuf> = config_directories
        .iter()
        .chain([&global_claude, &global_agents])
        .map(|p| resolve(p))
        .collect();
    let current = resolve(directory);
    let directories = if global_roots[..config_directories.len()].contains(&current)
        || options.project == Some(false)
    {
        vec![]
    } else {
        walk_up(directory)
    };
    let mut discovered: Vec<(PathBuf, PathBuf)> = Vec::new();
    for dir in &directories {
        // Resolve the parent too: missing children must honor symlinked global roots.
        let parent = resolve(dir);
        for name in [".claude", ".agents", ".opencode", NAMES[1], NAMES[0]] {
            discovered.push((dir.join(name), resolve(&parent.join(name))));
        }
    }
    let global_enabled = options.global != Some(false);
    let global_files: Vec<PathBuf> = config_directories
        .iter()
        .flat_map(|dir| NAMES.iter().map(move |n| resolve(&dir.join(n))))
        .collect();
    // Global sources must not re-enter through the project walk.
    let visible: Vec<PathBuf> = discovered
        .into_iter()
        .filter(|(_, resolved)| {
            if global_enabled {
                !global_roots.contains(resolved) && !global_files.contains(resolved)
            } else {
                !global_roots
                    .iter()
                    .any(|root| resolved == root || resolved.starts_with(root))
            }
        })
        .map(|(item, _)| item)
        .collect();
    let basename = |p: &PathBuf| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    let named = |name: &str| -> Vec<PathBuf> {
        let mut items: Vec<PathBuf> = visible
            .iter()
            .filter(|i| basename(i) == name)
            .cloned()
            .collect();
        items.reverse();
        items
    };
    let mut direct: Vec<PathBuf> = visible
        .iter()
        .filter(|i| ![".agents", ".claude", ".opencode"].contains(&basename(i).as_str()))
        .cloned()
        .collect();
    direct.reverse();
    let project = named(".opencode")
        .into_iter()
        .map(|path| ProjectRoot {
            present: is_dir(&path),
            path,
        })
        .collect();
    let mut claude = if global_enabled {
        vec![global_claude]
    } else {
        vec![]
    };
    claude.extend(named(".claude"));
    if options.claude == Some(false) {
        claude.clear();
    }
    // A custom system directory replaces platform discovery, so it also skips host MDM preferences.
    let preferences =
        if global_enabled && options.system == System::Platform && cfg!(target_os = "macos") {
            let user = user_name().unwrap_or_default();
            preference_paths(&user).into_iter().find(|p| p.is_file())
        } else {
            None
        };
    let mut agents = if global_enabled {
        vec![global_agents]
    } else {
        vec![]
    };
    agents.extend(named(".agents"));
    Sources {
        system: system.filter(|_| global_enabled).map(|path| ProjectRoot {
            present: is_dir(&path),
            path,
        }),
        preferences,
        global: global_enabled.then_some(global_directory),
        explicit: options
            .file
            .as_deref()
            .filter(|f| !f.is_empty())
            .map(|f| absolute(Path::new(f))),
        direct,
        project,
        claude: dedupe(claude),
        agents: dedupe(agents),
    }
}

impl Sources {
    /// `Config.compatibility()`: compatibility roots filtered to existing directories.
    pub fn compatibility(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        (
            self.claude.iter().filter(|p| is_dir(p)).cloned().collect(),
            self.agents.iter().filter(|p| is_dir(p)).cloned().collect(),
        )
    }

    /// `ConfigWatch.plan`.
    pub fn watch_plan(&self) -> Vec<WatchTarget> {
        plan(self)
    }
}

/// `ConfigWatch.inputs`: paths whose content or presence feeds the loaded config (2.4.1, #62158); other writes
/// under watched roots do not reload it. Compared without case everywhere: macOS volumes usually are too, and a
/// false match only costs a reload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inputs(std::collections::HashSet<String>);

fn input_key(file: &Path) -> String {
    lexical(file).to_string_lossy().to_lowercase()
}

impl Inputs {
    pub fn contains(&self, file: &Path) -> bool {
        self.0.contains(&input_key(file))
    }
}

/// The roots (system, global, project), their config file names, the direct, compatibility and explicit files, and
/// every file the load read with each one's real path.
pub fn inputs(sources: &Sources, references: &std::collections::BTreeSet<PathBuf>) -> Inputs {
    let roots: Vec<&Path> = sources
        .system
        .iter()
        .map(|s| s.path.as_path())
        .chain(sources.global.as_deref())
        .chain(sources.project.iter().map(|r| r.path.as_path()))
        .collect();
    let real = references
        .iter()
        .map(|file| oc_util::fs::canonicalize(file).unwrap_or_else(|_| file.clone()));
    let paths: Vec<PathBuf> = roots
        .iter()
        .map(|root| root.to_path_buf())
        .chain(
            roots
                .iter()
                .flat_map(|root| NAMES.iter().map(move |name| root.join(name))),
        )
        .chain(sources.direct.iter().cloned())
        .chain(sources.claude.iter().cloned())
        .chain(sources.agents.iter().cloned())
        .chain(sources.explicit.iter().cloned())
        .chain(references.iter().cloned())
        .chain(real)
        .collect();
    Inputs(paths.iter().map(|p| input_key(p)).collect())
}

/// Directories never descended into by scans and recursive watches (`FSUtil.ignoredDirectories`).
pub const IGNORED_DIRECTORIES: [&str; 5] = ["node_modules", ".git", ".venv", "venv", "__pycache__"];

/// Ignore globs for recursive directory watches (`FSUtil.ignoreGlobs`).
pub const WATCH_IGNORE: [&str; 6] = [
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "__pycache__",
    "**/{node_modules,.git,.venv,venv,__pycache__}/**",
];

/// Debounce applied to reload requests and to domain plugin rebuilds.
pub const DEBOUNCE_MS: u64 = 100;

/// Wellknown refresh period when any wellknown source exists.
pub const WELLKNOWN_REFRESH_MS: u64 = 10 * 60 * 1000;

/// One watch the core should maintain (`Watcher.WatchInput`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum WatchTarget {
    /// Recursive watch of a config root.
    Directory {
        path: PathBuf,
        #[serde(rename = "type")]
        kind: DirectoryKind,
        ignore: Vec<String>,
    },
    /// Non-recursive watch of `path` reporting only the listed child names.
    Entries {
        path: PathBuf,
        #[serde(rename = "type")]
        kind: EntriesKind,
        names: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectoryKind {
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntriesKind {
    Entries,
}

impl WatchTarget {
    /// Reconciliation key (`JSON.stringify(target)`).
    pub fn key(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
    pub fn path(&self) -> &Path {
        match self {
            WatchTarget::Directory { path, .. } | WatchTarget::Entries { path, .. } => path,
        }
    }
}

/// `ConfigWatch.plan`: recursive watches on the global dir and present `.opencode` dirs, plus a
/// parent `entries` watch for every other candidate not inside a watched directory.
pub fn plan(sources: &Sources) -> Vec<WatchTarget> {
    let mut directories: Vec<PathBuf> = sources
        .system
        .iter()
        .filter(|r| r.present)
        .map(|r| r.path.clone())
        .collect();
    directories.extend(sources.global.iter().cloned());
    directories.extend(
        sources
            .project
            .iter()
            .filter(|r| r.present)
            .map(|r| r.path.clone()),
    );
    let mut files: Vec<PathBuf> = sources.system.iter().map(|r| r.path.clone()).collect();
    files.extend(sources.direct.iter().cloned());
    files.extend(sources.project.iter().map(|r| r.path.clone()));
    files.extend(sources.claude.iter().cloned());
    files.extend(sources.agents.iter().cloned());
    files.extend(sources.explicit.iter().cloned());
    let mut parents: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for file in files {
        if directories.iter().any(|d| &file != d && contains(d, &file)) {
            continue;
        }
        let parent = file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        match parents.iter_mut().find(|(p, _)| p == &parent) {
            Some((_, names)) => names.push(name),
            None => parents.push((parent, vec![name])),
        }
    }
    let mut out: Vec<WatchTarget> = directories
        .into_iter()
        .map(|path| WatchTarget::Directory {
            path,
            kind: DirectoryKind::Directory,
            ignore: WATCH_IGNORE.iter().map(|s| s.to_string()).collect(),
        })
        .collect();
    for (path, names) in parents {
        let mut names = dedupe(names.into_iter().map(PathBuf::from).collect())
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        names.sort();
        out.push(WatchTarget::Entries {
            path,
            kind: EntriesKind::Entries,
            names,
        });
    }
    // Map semantics: later duplicates replace earlier ones under the same key.
    let mut unique: Vec<WatchTarget> = Vec::new();
    for target in out {
        if let Some(i) = unique.iter().position(|t| t.key() == target.key()) {
            unique[i] = target;
        } else {
            unique.push(target);
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_directory_resolves_per_platform() {
        assert_eq!(
            system_directory("darwin", "C:\\Windows"),
            PathBuf::from("/Library/Application Support/opencode")
        );
        assert_eq!(
            system_directory("linux", "C:\\Windows"),
            PathBuf::from("/etc/opencode")
        );
    }

    /// 2.5.1 #69132: `%ProgramData%`, `%SystemDrive%` and `%ALLUSERSPROFILE%` are whatever the
    /// launching process set, so the Windows directory decides the drive instead.
    #[test]
    fn windows_system_directory_follows_the_windows_directory_not_the_environment() {
        let set = |name: &str, value: &str| unsafe { std::env::set_var(name, value) };
        set("ProgramData", "D:\\Redirected");
        set("ALLUSERSPROFILE", "D:\\Redirected");
        set("SystemDrive", "D:");
        assert_eq!(
            system_directory("win32", "E:\\WINDOWS"),
            PathBuf::from("E:\\ProgramData\\opencode")
        );
        assert_eq!(
            system_directory("win32", "C:\\Windows"),
            PathBuf::from("C:\\ProgramData\\opencode")
        );
    }

    #[test]
    fn windows_root_handles_drive_and_unc() {
        assert_eq!(windows_root("C:\\Windows"), "C:\\");
        assert_eq!(windows_root("C:"), "C:");
        assert_eq!(
            windows_root("\\\\server\\share\\Windows"),
            "\\\\server\\share\\"
        );
    }

    #[test]
    fn preference_paths_require_a_single_segment_name() {
        let machine = PathBuf::from("/Library/Managed Preferences/ai.opencode.managed.plist");
        assert_eq!(
            preference_paths("alex"),
            [
                PathBuf::from("/Library/Managed Preferences/alex/ai.opencode.managed.plist"),
                machine.clone(),
            ]
        );
        for user in ["", ".", "..", "../../tmp/evil", "a/b", "a\0b"] {
            assert_eq!(preference_paths(user), [machine.clone(), machine.clone()]);
        }
    }

    /// 2.5.1 #69132: the account comes from the user database, so a child process with a forged
    /// `$USER` cannot redirect the per-user managed preferences plist.
    #[cfg(unix)]
    #[test]
    fn user_name_reads_the_user_database() {
        let forged = |name: &str, value: &str| unsafe { std::env::set_var(name, value) };
        forged("USER", "../../tmp/evil");
        forged("LOGNAME", "../../tmp/evil");
        let expected = String::from_utf8(
            std::process::Command::new("/usr/bin/id")
                .arg("-un")
                .output()
                .expect("id -un")
                .stdout,
        )
        .expect("utf-8")
        .trim()
        .to_string();
        assert_eq!(user_name().as_deref(), Some(expected.as_str()));
    }
}

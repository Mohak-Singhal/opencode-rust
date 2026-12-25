//! `upgrade` / `uninstall` (`handlers/upgrade.ts`, `uninstall.ts`, `services/updater.ts`).
//!
//! Installation-aware updater: curl-owned installations use the signed native release
//! updater; Homebrew/npm/Bun/pnpm/Yarn installations are upgraded through their owning
//! package managers. Unknown managers are rejected rather than overwritten.
//! `uninstall` retains upstream's package-manager commands and error formatting.

use std::path::{Path, PathBuf};

use oc_util::Global;
use serde_json::Value;

use super::auth::{Flow, handle_prompt_errors};
use crate::cli::parse::Input;
use crate::release;
use crate::service;
use crate::ui;

fn home() -> PathBuf {
    std::env::var_os("OPENCODE_TEST_HOME")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

/// `executable`: the real path of the running binary.
fn executable() -> PathBuf {
    let exe = exe();
    oc_util::fs::canonicalize(&exe).unwrap_or(exe)
}

/// WinGet's package identifier and the arguments every `winget` call passes.
const WINGET_PACKAGE: &str = "Anomaly.OpenCode";
const WINGET_ARGS: &[&str] = &[
    "--id",
    WINGET_PACKAGE,
    "--exact",
    "--source",
    "winget",
    "--accept-source-agreements",
    "--disable-interactivity",
];

/// `installedWinget`: WinGet extracts portable packages into a directory named after the package identifier.
fn installed_winget(executable: &Path) -> bool {
    regex::Regex::new(r"(?i)[\\/]winget[\\/]packages[\\/]anomaly\.opencode_")
        .expect("constant regex")
        .is_match(&executable.to_string_lossy())
}

/// The package-manager probes, the ones named in the executable's path first (`checks.sort`).
fn probe_order(executable: &Path) -> Vec<&'static str> {
    let parts: Vec<String> = executable
        .to_string_lossy()
        .to_lowercase()
        .split(std::path::MAIN_SEPARATOR)
        .map(|p| p.strip_prefix('.').unwrap_or(p).to_string())
        .collect();
    let mut order = vec!["npm", "pnpm", "bun", "yarn", "vp"];
    order.sort_by_key(|m| !parts.iter().any(|p| p == m));
    order
}

/// `installedPackage`: the npm package owning the executable, if any.
fn installed_package() -> Option<String> {
    let real = oc_util::fs::canonicalize(exe()).ok()?;
    let pkg = real.parent()?.parent()?.join("package.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&pkg).ok()?).ok()?;
    let name = v.get("name")?.as_str()?.to_string();
    let re = regex::Regex::new(r"^@opencode(?:-ai)?/cli(?:-node)?$").expect("constant regex");
    if !re.is_match(&name) {
        return None;
    }
    let dir = pkg.parent()?;
    let owns = match v.get("bin") {
        Some(Value::String(s)) => {
            oc_util::fs::canonicalize(dir.join(s)).ok().as_ref() == Some(&real)
        }
        Some(Value::Object(m)) => m
            .values()
            .filter_map(Value::as_str)
            .any(|s| oc_util::fs::canonicalize(dir.join(s)).ok().as_ref() == Some(&real)),
        _ => false,
    };
    owns.then_some(name)
}

fn brew_formula_for(path: &Path) -> Option<String> {
    let real = path.display().to_string();
    ["opencode-rs", "opencode", "opencode-beta", "opencode-v2"]
        .iter()
        .find(|f| real.contains(&format!("/Cellar/{f}/")))
        .map(|f| f.to_string())
}

fn brew_formula() -> Option<String> {
    let real = oc_util::fs::canonicalize(exe()).ok()?;
    brew_formula_for(&real)
}

/// The npm/Bun lifecycle installer persists `{manager}` next to the native
/// bundle; read it even when the binary is invoked directly (no launcher env).
fn marker_manager(executable: &Path) -> Option<String> {
    for anc in executable.ancestors() {
        for cand in [
            anc.join("package-manager.json"),
            anc.join("native").join("package-manager.json"),
        ] {
            let Ok(text) = std::fs::read_to_string(&cand) else {
                continue;
            };
            if let Ok(v) = serde_json::from_str::<Value>(&text)
                && let Some(m) = v.get("manager").and_then(Value::as_str)
                && matches!(m, "npm" | "bun" | "pnpm" | "yarn")
            {
                return Some(m.to_string());
            }
        }
    }
    None
}

/// This fork's npm package (`opencode-rs`) stores the native binary under
/// `<pkg>/native/...`; an ancestor `package.json` with that name owns it.
fn fork_package(executable: &Path) -> Option<String> {
    for anc in executable.ancestors() {
        let pkg = anc.join("package.json");
        let Ok(text) = std::fs::read_to_string(&pkg) else {
            continue;
        };
        if let Ok(v) = serde_json::from_str::<Value>(&text)
            && v.get("name").and_then(Value::as_str) == Some("opencode-rs")
        {
            return Some("opencode-rs".to_string());
        }
    }
    None
}

/// `updater.method()`
pub fn detect_method() -> Option<String> {
    let executable = executable();
    // npm/Bun launcher executes the shared native bundle; its path alone does
    // not reveal the owning package manager. The launcher sets this marker.
    if let Ok(manager) = std::env::var("OPENCODE_RS_PACKAGE_MANAGER")
        && matches!(manager.as_str(), "npm" | "bun" | "pnpm" | "yarn")
    {
        return Some(manager);
    }
    if let Some(manager) = marker_manager(&executable) {
        return Some(manager);
    }
    let own_install = home().join(".local/share/opencode-rust");
    if executable.starts_with(&own_install) {
        return Some("curl".into());
    }
    let curl_path = home().join(".opencode").join("bin").join(if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    });
    let curl = oc_util::fs::canonicalize(&curl_path).unwrap_or(curl_path);
    if executable == curl {
        return Some("curl".into());
    }
    if brew_formula().is_some() {
        return Some("brew".into());
    }
    if installed_winget(&executable) {
        return Some("winget".into());
    }
    let pkg = installed_package().or_else(|| fork_package(&executable))?;
    let check = |cmd: &str, args: &[&str]| -> Option<String> {
        let out = std::process::Command::new(cmd)
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    for method in probe_order(&executable) {
        let found = match method {
            "npm" | "pnpm" => {
                check(method, &["list", "-g", "--depth=0", &pkg]).is_some_and(|o| o.contains(&pkg))
            }
            "bun" => check("bun", &["pm", "ls", "-g"]).is_some_and(|o| o.contains(&pkg)),
            "yarn" => check("yarn", &["global", "list"]).is_some_and(|o| o.contains(&pkg)),
            _ => check("vp", &["list", "-g", "--json", &pkg]).is_some_and(|o| {
                serde_json::from_str::<Vec<Value>>(&o)
                    .ok()
                    .is_some_and(|a| {
                        a.iter()
                            .any(|x| x.get("name").and_then(Value::as_str) == Some(&pkg))
                    })
            }),
        };
        if found {
            return Some(method.into());
        }
    }
    None
}

/// Package managers retain ownership of their installed executable. Never run the
/// native binary replacement path on package-managed installations.
pub(super) fn package_upgrade_command(method: &str) -> Option<Vec<String>> {
    let owned = |parts: &[&str]| -> Vec<String> { parts.iter().map(|s| s.to_string()).collect() };
    match method {
        "brew" => {
            let formula = brew_formula().unwrap_or_else(|| "opencode-rs".to_string());
            Some(vec!["brew".into(), "upgrade".into(), formula])
        }
        "npm" => Some(owned(&["npm", "update", "-g", "opencode-rs"])),
        "pnpm" => Some(owned(&["pnpm", "update", "-g", "opencode-rs"])),
        "bun" => Some(owned(&["bun", "update", "-g", "opencode-rs"])),
        "yarn" => Some(owned(&["yarn", "global", "upgrade", "opencode-rs"])),
        _ => None,
    }
}

/// Who owns this installation, and therefore who may replace the binary.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Ownership {
    /// Standalone/curl release binary: the signed native updater may replace it.
    Native,
    /// A package manager owns it: only that manager may upgrade it.
    Managed(String),
    /// A local/source build: never overwrite; print manual rebuild guidance.
    SourceBuild,
}

/// Pure ownership classification from a detected install method and build type.
pub(super) fn ownership_for(method: Option<&str>, installed: &release::Installed) -> Ownership {
    match method {
        Some("curl") => Ownership::Native,
        Some(m) => Ownership::Managed(m.to_string()),
        None => match installed {
            release::Installed::Release { .. } => Ownership::Native,
            release::Installed::Local { .. } => Ownership::SourceBuild,
        },
    }
}

/// The shared ownership decision used by the CLI and the TUI (including the
/// background auto-updater, which must never bypass a package manager).
pub(super) fn ownership(installed: &release::Installed) -> Ownership {
    ownership_for(detect_method().as_deref(), installed)
}

/// `conciseDetail`: the last 12 non-empty lines (at most 2,000 chars) of a command's output.
fn concise(text: &str) -> String {
    let stripped = crate::cli::help::strip_ansi(text);
    let lines: Vec<&str> = stripped
        .trim()
        .split(['\r', '\n'])
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(12)..].join("\n");
    let count = tail.chars().count();
    let clipped = count > 2_000;
    let detail = if clipped {
        format!("…{}", tail.chars().skip(count - 1_999).collect::<String>())
    } else {
        tail
    };
    if detail.is_empty() || (lines.len() <= 12 && !clipped) {
        return detail;
    }
    format!("{detail}\n\nOutput shortened to the last 12 lines.")
}

/// `resultDetail`
fn detail_of(o: &std::process::Output) -> String {
    let stderr = concise(&String::from_utf8_lossy(&o.stderr));
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = concise(&String::from_utf8_lossy(&o.stdout));
    if !stdout.is_empty() {
        return stdout;
    }
    format!(
        "The command exited with code {} without any error output.",
        o.status.code().unwrap_or(1)
    )
}

/// `handlers/upgrade.ts`, for opencode-rs's GitHub releases (`crate::release`): the latest release or `target`,
/// "already installed" when there is nothing to do, a confirmation before replacing a local build, then the
/// download, checksum, `--version` check and the swap of the executable. A running background service is
/// restarted on the new binary; a stopped one stays stopped.
pub async fn upgrade(global: &Global, input: &Input) -> anyhow::Result<i32> {
    Ok(handle_prompt_errors(
        async {
            ui::intro("Upgrade");
            release::cleanup_old();
            let platform = release::PLATFORM.ok_or_else(release::unsupported_platform)?;
            let source = release::Source::from_env();
            let exe = source.executable()?;
            let check_only = input.flag("check");
            let yes = input.flag("yes");
            let channel_str = input.str("channel");
            let channel = match channel_str.as_deref() {
                None => release::Channel::Stable,
                Some(s) => release::Channel::parse(s).ok_or_else(|| {
                    Flow::Error(anyhow::anyhow!(
                        "Invalid channel: {s} (expected stable or prerelease)"
                    ))
                })?,
            };
            let target = input.str("targetVersion").or_else(|| input.str("target"));
            if let Some(t) = &target
                && release::AppVersion::parse(t).is_none()
            {
                return Err(Flow::Error(anyhow::anyhow!("Invalid version: {t}")));
            }
            let ownership = ownership(&source.installed);
            // A managed install is updated only by its own package manager; a
            // source build is never overwritten by the signed updater.
            if !check_only {
                if matches!(ownership, Ownership::SourceBuild) {
                    return Err(Flow::Error(anyhow::anyhow!(
                        "This is a local/source build, not a managed release installation. The signed updater will not replace it. Rebuild from source with ./run.sh, or install a signed release with install.sh from https://opencode-rs.github.io/."
                    )));
                }
                if let Ownership::Managed(method) = &ownership {
                let command = package_upgrade_command(method).ok_or_else(|| {
                    Flow::Error(anyhow::anyhow!(
                        "Unsupported installation manager: {method}. Upgrade it using its own package manager."
                    ))
                })?;
                let display = command.join(" ");
                if target.is_some() || channel != release::Channel::Stable {
                    return Err(Flow::Error(anyhow::anyhow!(
                        "Version targets and prerelease channels are not supported for {method}-managed upgrades. Run: {display}"
                    )));
                }
                if !yes {
                    if !ui::interactive() {
                        return Err(Flow::Error(anyhow::anyhow!(
                            "Package-manager upgrade requires confirmation. Run with --yes, or manually: {display}"
                        )));
                    }
                    if !ui::confirm(&format!("Run {display} and restart OpenCode Rust afterward?"), false)? {
                        ui::outro("Cancelled");
                        return Ok::<(), Flow>(());
                    }
                }
                ui::log::info(&format!("Running {display}"));
                let output = tokio::process::Command::new(&command[0])
                    .args(&command[1..])
                    .kill_on_drop(true)
                    .output()
                    .await
                    .map_err(|e| Flow::Error(anyhow::anyhow!("Cannot launch {display}: {e}")))?;
                if !output.status.success() {
                    return Err(Flow::Error(anyhow::anyhow!(
                        "{display} failed: {}",
                        detail_of(&output)
                    )));
                }
                ui::log::info(&format!("{display} completed. Restart OpenCode Rust to use the updated version."));
                ui::outro("Done");
                return Ok::<(), Flow>(());
                }
            }
            let installed = source.installed.clone();
            let found = match target.as_deref() {
                Some(t) => release::fetch(&source, Some(t), std::time::Duration::from_secs(10)).await?,
                None => release::fetch_latest(&source, channel, std::time::Duration::from_secs(10)).await?,
            };
            let version = &found.version;
            let current_display = installed.build().unwrap_or("a local build");
            if check_only {
                let status = match &installed {
                    release::Installed::Release { version: current, .. } if current == version => {
                        "up to date"
                    }
                    release::Installed::Release { version: current, .. } if current > version => {
                        "newer than target"
                    }
                    _ => "update available",
                };
                ui::log::info(&format!(
                    "Current: {current_display} (compat {})",
                    oc_util::version::VERSION
                ));
                ui::log::info(&format!(
                    "Target:  {version} (tag {}, channel {}, {status})",
                    found.tag,
                    if found.prerelease { "prerelease" } else { "stable" }
                ));
                let sig_present = found.asset("SHA256SUMS.sig").is_some();
                let key_ok = release::trusted_release_key().is_ok();
                ui::log::info(&format!(
                    "Verification: signature asset {}, pinned release key {}",
                    if sig_present { "present" } else { "missing" },
                    if key_ok { "configured" } else { "not configured in this build" }
                ));
                let ownership_line = match &ownership {
                    Ownership::Native => "standalone/curl release (signed updater)".to_string(),
                    Ownership::Managed(m) => {
                        format!("managed by {m} (upgraded via its own package manager)")
                    }
                    Ownership::SourceBuild => "local/source build (not auto-updatable)".to_string(),
                };
                ui::log::info(&format!("Installation: {ownership_line}"));
                if let Some(body) = &found.body {
                    let preview: String = body.lines().take(10).collect::<Vec<_>>().join("\n");
                    if !preview.is_empty() {
                        ui::log::message(&preview);
                    }
                }
                ui::outro("Done");
                return Ok::<(), Flow>(());
            }
            match &installed {
                release::Installed::Release { version: current, .. } => {
                    if current == version {
                        ui::log::warn(&format!(
                            "opencode-rs upgrade skipped: {version} is already installed"
                        ));
                        ui::outro("Done");
                        return Ok(());
                    }
                    if current > version && target.is_none() {
                        ui::log::warn(&format!(
                            "opencode-rs upgrade skipped: {current} is already installed, newer than the latest {} release ({version})",
                            channel.as_str()
                        ));
                        ui::outro("Done");
                        return Ok(());
                    }
                    if current > version && target.is_some() {
                        ui::log::warn(&format!(
                            "Requested downgrade: {current} → {version}."
                        ));
                        if !yes {
                            if !ui::interactive() {
                                return Err(Flow::Error(anyhow::anyhow!(
                                    "Refusing to downgrade from {current} to {version} without --yes."
                                )));
                            }
                            if !ui::confirm(
                                &format!("Downgrade opencode-rs from {current} to {version}?"),
                                false,
                            )? {
                                ui::outro("Cancelled");
                                return Ok(());
                            }
                        }
                    }
                }
                release::Installed::Local { build } => {
                    let build = build.as_deref().map(|b| format!(" ({b})")).unwrap_or_default();
                    ui::log::warn(&format!("This opencode-rs is a local build{build}, not a release."));
                    if !yes {
                        if !ui::interactive() {
                            return Err(Flow::Error(anyhow::anyhow!(
                                "Refusing to replace a local build with {version} without --yes (non-interactive)."
                            )));
                        }
                        if !ui::confirm(&format!("Replace it with opencode-rs {version}?"), false)? {
                            ui::outro("Cancelled");
                            return Ok(());
                        }
                    }
                }
            }
            ui::log::info(&format!(
                "From {current_display} → {version} ({})",
                found.tag
            ));
            // Before downloading anything.
            release::check_writable(&exe, &found.page)?;
            let trusted_key = release::trusted_release_key()?;
            let progress = ui::Spinner::start("Downloading, verifying signature, and installing...");
            let cancel = std::sync::atomic::AtomicBool::new(false);
            if let Err(e) = release::install_with_options(
                global,
                &found,
                platform,
                &exe,
                &trusted_key,
                source.token.as_deref(),
                &|_| {},
                &cancel,
            )
            .await
            {
                progress.stop("Upgrade failed", 1);
                return Err(Flow::Error(e.into()));
            }
            progress.stop("Upgrade complete (signature verified, CLI and workers updated)", 0);
            restart_running_service(global, &exe).await;
            ui::outro("Done");
            Ok::<(), Flow>(())
        }

    ).await)
}

/// Restarts the background service of this channel on the new executable if it is running (the code path of
/// `opencode-rs service restart`). A stopped service is left stopped.
async fn restart_running_service(global: &Global, exe: &Path) {
    let mut options = service::ServiceConfig::new(global).options(false);
    if service::discover(&options.file, None).await.is_none() {
        return;
    }
    // After the swap the running executable's own path no longer names it on Linux (`/proc/self/exe` reads
    // "… (deleted)"), so start the service from the path that was replaced.
    if let Some(first) = options.command.first_mut() {
        *first = exe.display().to_string();
    }
    let progress = ui::Spinner::start("Restarting the background service...");
    match super::restart_service(&options).await {
        Ok(_) => progress.stop("Background service restarted", 0),
        Err(e) => {
            progress.stop("Could not restart the background service", 1);
            ui::log::warn(&format!(
                "{e}\nRun opencode-rs service restart to use the new version."
            ));
        }
    }
}

fn removal(method: Option<&str>) -> Option<Vec<String>> {
    if method == Some("winget") {
        return Some(
            ["winget", "uninstall"]
                .iter()
                .chain(WINGET_ARGS)
                .map(|a| a.to_string())
                .collect(),
        );
    }
    let pkg = installed_package()
        .or_else(|| fork_package(&executable()))
        .unwrap_or_else(|| "opencode-rs".to_string());
    let c: Vec<&str> = match method? {
        "npm" => vec!["npm", "uninstall", "--global"],
        "pnpm" => vec!["pnpm", "remove", "--global"],
        "bun" => vec!["bun", "remove", "--global"],
        "yarn" => vec!["yarn", "global", "remove"],
        "vp" => vec!["vp", "uninstall", "-g"],
        _ => return None,
    };
    Some(c.into_iter().map(String::from).chain([pkg]).collect())
}

fn shell_configs() -> Vec<PathBuf> {
    let home = home();
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bash".into());
    let name = Path::new(&shell)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let zdot = std::env::var_os("ZDOTDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.clone());
    let mut list = match name.as_str() {
        "fish" => vec![
            home.join(".config/fish/config.fish"),
            xdg.join("fish/config.fish"),
        ],
        "zsh" => vec![
            zdot.join(".zshrc"),
            zdot.join(".zshenv"),
            xdg.join("zsh/.zshrc"),
            xdg.join("zsh/.zshenv"),
        ],
        "ash" | "sh" => vec![home.join(".ashrc"), home.join(".profile")],
        _ => vec![
            home.join(".bashrc"),
            home.join(".bash_profile"),
            home.join(".profile"),
            xdg.join("bash/.bashrc"),
            xdg.join("bash/.bash_profile"),
        ],
    };
    let mut seen = std::collections::HashSet::new();
    list.retain(|p| seen.insert(p.clone()));
    list.into_iter()
        .filter(|f| {
            std::fs::read_to_string(f)
                .ok()
                .is_some_and(|t| clean_shell_config(&t) != t)
        })
        .collect()
}

/// `cleanShellConfig`
pub fn clean_shell_config(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let opencode = |l: &str| {
        let t = l.trim();
        (t.starts_with("export PATH=") || t.starts_with("fish_add_path "))
            && t.contains(".opencode/bin")
    };
    let mut out = vec![];
    for (i, l) in lines.iter().enumerate() {
        if opencode(l) {
            continue;
        }
        if l.trim() == "# opencode" && lines.get(i + 1).is_some_and(|n| opencode(n)) {
            continue;
        }
        out.push(*l);
    }
    out.join("\n")
}

pub async fn uninstall(global: &Global, input: &Input) -> anyhow::Result<i32> {
    Ok(handle_prompt_errors(
        async {
            ui::intro("Uninstall OpenCode");
            let method = detect_method();
            let remove_cmd = removal(method.as_deref());
            let services: Vec<PathBuf> = std::fs::read_dir(&global.state)
                .map(|rd| {
                    let re = regex::Regex::new(r"^service(?:-.*)?\.json$").expect("constant regex");
                    let mut v: Vec<PathBuf> = rd
                        .filter_map(|e| e.ok())
                        .filter(|e| re.is_match(&e.file_name().to_string_lossy()))
                        .map(|e| e.path())
                        .collect();
                    v.sort();
                    v
                })
                .unwrap_or_default();
            let exe = exe();
            let shared_bin = exe.parent().and_then(|d| std::fs::read_dir(d).ok()).is_some_and(|rd| rd.count() > 1);
            let shells = if method.as_deref() == Some("curl") && !shared_bin { shell_configs() } else { vec![] };
            ui::log::info(&format!("Installation method: {}", method.as_deref().unwrap_or("unknown")));
            let mut lines = vec!["The following global files will be removed (shared by OpenCode versions and channels):".to_string()];
            if global.cache.exists() {
                lines.push(format!("  Cache: {}", global.cache.display()));
            }
            for s in &services {
                lines.push(format!("  Stop background service and persistent terminals: {}", s.display()));
            }
            for s in &shells {
                lines.push(format!("  Shell PATH: {}", s.display()));
            }
            if let Some(c) = &remove_cmd {
                lines.push(format!("  Package: {}", c.join(" ")));
            }
            if method.as_deref() == Some("curl") {
                lines.push(format!("  Binary (manual removal): {}", exe.display()));
            }
            ui::log::message(&lines.join("\n"));
            if method.is_none() {
                ui::log::warn("Could not detect the installation method. Remove the installation manually after cleanup.");
            }
            if input.flag("dryRun") {
                ui::log::warn("Dry run - no changes made");
                ui::outro("Done");
                return Ok::<(), Flow>(());
            }
            if !input.flag("force") {
                if !ui::interactive() {
                    return Err(Flow::Error(anyhow::anyhow!(
                        "Use --force to uninstall without an interactive terminal, or --dry-run to preview."
                    )));
                }
                if !ui::confirm("Are you sure you want to uninstall?", false)? {
                    ui::outro("Cancelled");
                    return Ok(());
                }
            }
            let sp = ui::Spinner::start("Stopping background services...");
            for s in &services {
                service::shutdown_persistent_pty(s).await;
                if let Err(e) = service::stop(s, service::Pty::Clear).await {
                    sp.stop("Failed to stop background services", 1);
                    return Err(e.into());
                }
            }
            sp.stop("Background services stopped", 0);
            let mut errors = vec![];
            let sp = ui::Spinner::start("Removing Cache...");
            match tokio::fs::remove_dir_all(&global.cache).await {
                Ok(()) => sp.stop("Removed Cache", 0),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => sp.stop("Removed Cache", 0),
                Err(e) => {
                    sp.stop("Failed to remove Cache", 1);
                    errors.push(format!("Cache: {e}"));
                }
            }
            for f in &shells {
                if let Err(e) = async {
                    let t = tokio::fs::read_to_string(f).await?;
                    tokio::fs::write(f, clean_shell_config(&t)).await
                }
                .await
                {
                    errors.push(format!("Shell config {}: {e}", f.display()));
                }
            }
            if let Some(c) = &remove_cmd {
                let display = c.join(" ");
                let sp = ui::Spinner::start(&format!("Running {display}..."));
                match tokio::process::Command::new(&c[0]).args(&c[1..]).kill_on_drop(true).output().await {
                    Ok(o) if o.status.success() => sp.stop("Package removed", 0),
                    other => {
                        sp.stop("Package manager uninstall failed", 1);
                        errors.push(match other {
                            Ok(o) => detail_of(&o),
                            Err(e) => e.to_string(),
                        });
                        ui::log::warn(&format!("Run manually: {display}"));
                    }
                }
            }
            if method.as_deref() == Some("curl") {
                ui::log::message("To finish removing the binary, run:");
                ui::log::info(&format!("  rm '{}'", exe.display().to_string().replace('\'', "'\\''")));
            }
            if !errors.is_empty() {
                return Err(Flow::Error(anyhow::anyhow!(errors.join("\n"))));
            }
            ui::outro("Done");
            Ok(())
        }

    ).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_upgrade_commands_are_owned_by_managers() {
        let join = |m: &str| package_upgrade_command(m).map(|c| c.join(" "));
        assert_eq!(join("npm").as_deref(), Some("npm update -g opencode-rs"));
        assert_eq!(join("bun").as_deref(), Some("bun update -g opencode-rs"));
        assert_eq!(join("pnpm").as_deref(), Some("pnpm update -g opencode-rs"));
        assert_eq!(
            join("yarn").as_deref(),
            Some("yarn global upgrade opencode-rs")
        );
        // Outside a Cellar path the brew command falls back to our formula name.
        let brew = join("brew").expect("brew command");
        assert!(brew == "brew upgrade opencode-rs" || brew.starts_with("brew upgrade opencode"));
        assert!(package_upgrade_command("curl").is_none());
        assert!(package_upgrade_command("winget").is_none());
    }

    #[test]
    fn marker_manager_reads_persisted_bundle_marker() {
        let dir = std::env::temp_dir().join(format!("oc-marker-test-{}", std::process::id()));
        let native = dir.join("native").join("v2.6.3-rs.2");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(
            dir.join("native").join("package-manager.json"),
            "{\"manager\":\"bun\"}\n",
        )
        .unwrap();
        let exe = native.join("opencode-rs");
        assert_eq!(marker_manager(&exe).as_deref(), Some("bun"));
        std::fs::write(
            dir.join("native").join("package-manager.json"),
            "{\"manager\":\"evil\"}\n",
        )
        .unwrap();
        assert_eq!(marker_manager(&exe), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn winget_installs() {
        let p = |s: &str| PathBuf::from(s);
        assert!(installed_winget(&p(
            r"C:\Users\u\AppData\Local\Microsoft\WinGet\Packages\Anomaly.OpenCode_Microsoft.Winget.Source_8wekyb3d8bbwe\opencode.exe"
        )));
        assert!(installed_winget(&p(
            "/x/winget/packages/anomaly.opencode_abc/opencode"
        )));
        assert!(!installed_winget(&p("/usr/local/bin/opencode")));
        assert_eq!(
            removal(Some("winget")).unwrap().join(" "),
            "winget uninstall --id Anomaly.OpenCode --exact --source winget --accept-source-agreements --disable-interactivity"
        );
    }

    #[test]
    fn probes_start_with_the_manager_in_the_path() {
        let sep = std::path::MAIN_SEPARATOR;
        let path = PathBuf::from(format!(
            "{sep}home{sep}u{sep}.bun{sep}install{sep}global{sep}node_modules{sep}x{sep}bin{sep}opencode"
        ));
        assert_eq!(probe_order(&path), ["bun", "npm", "pnpm", "yarn", "vp"]);
        let path = PathBuf::from(format!("{sep}usr{sep}lib{sep}node_modules{sep}opencode"));
        assert_eq!(probe_order(&path), ["npm", "pnpm", "bun", "yarn", "vp"]);
    }

    #[test]
    fn shell_cleanup() {
        let t = "a\n# opencode\nexport PATH=/home/u/.opencode/bin:$PATH\nb";
        assert_eq!(clean_shell_config(t), "a\nb");
    }

    #[test]
    fn ownership_and_delegation_across_all_five_install_types() {
        let release_build = release::Installed::from_build(Some("2.6.7-rs.1"));
        let local_build = release::Installed::from_build(None);

        // 1. Standalone / curl install -> Native signed updater owns replacement.
        assert_eq!(
            ownership_for(Some("curl"), &release_build),
            Ownership::Native
        );
        assert_eq!(ownership_for(None, &release_build), Ownership::Native);
        assert!(package_upgrade_command("curl").is_none());

        // 2. npm global install -> Managed("npm"), delegates to `npm update -g opencode-rs`.
        assert_eq!(
            ownership_for(Some("npm"), &release_build),
            Ownership::Managed("npm".into())
        );
        assert_eq!(
            package_upgrade_command("npm")
                .map(|c| c.join(" "))
                .as_deref(),
            Some("npm update -g opencode-rs")
        );

        // 3. Bun global install -> Managed("bun"), delegates to `bun update -g opencode-rs`.
        assert_eq!(
            ownership_for(Some("bun"), &release_build),
            Ownership::Managed("bun".into())
        );
        assert_eq!(
            package_upgrade_command("bun")
                .map(|c| c.join(" "))
                .as_deref(),
            Some("bun update -g opencode-rs")
        );

        // 4. Homebrew install -> Managed("brew"), Cellar formula detection & brew upgrade delegation.
        assert_eq!(
            brew_formula_for(Path::new(
                "/opt/homebrew/Cellar/opencode-rs/2.6.7-rs.1/bin/opencode-rs"
            ))
            .as_deref(),
            Some("opencode-rs")
        );
        assert_eq!(
            ownership_for(Some("brew"), &release_build),
            Ownership::Managed("brew".into())
        );
        assert!(
            package_upgrade_command("brew")
                .map(|c| c.join(" "))
                .is_some_and(
                    |s| s == "brew upgrade opencode-rs" || s.starts_with("brew upgrade opencode")
                )
        );

        // 5. Local / source build -> SourceBuild (never overwritten by TUI /update or auto-updater).
        assert_eq!(ownership_for(None, &local_build), Ownership::SourceBuild);
    }
}

//! Skills (`core/skill.ts`, `core/plugin/skill.ts`, `core/config/plugin/skill.ts`, compatibility roots).

use std::path::PathBuf;

use indexmap::IndexMap;
use oc_config::sources::{Skill, SkillSource};

use crate::location::Location;

pub mod discovery;

const OPENCODE_CONTENT: &str = include_str!("../../../assets/skill/opencode.md");
const REPORT_CONTENT: &str = include_str!("../../../assets/skill/report.md");
/// `BrowserSkill.info.content` (plugin-browser/src/skill.ts), its operation list included.
const BROWSER_CONTENT: &str = include_str!("../../../assets/skill/browser.md");
const BROWSER_DESCRIPTION: &str = "Use the in-app browser: open and read pages, click and fill forms, take screenshots, check console and network logs, and profile performance and memory. Load it before your first browser tool call.";
pub const OPENCODE_DESCRIPTION: &str = "Use this skill for any question about OpenCode itself, including how OpenCode works, using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the CLI, TUI, desktop app, and web app.";
const REPORT_DESCRIPTION: &str = "Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, add user-specific reproduction context, and publish the issue with GitHub CLI.";

fn os_type() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows_NT",
        other => other,
    }
}

fn os_release() -> String {
    #[cfg(unix)]
    {
        // SAFETY: `utsname` is a plain C struct of byte arrays, for which all-zero bytes is a valid value.
        let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
        // SAFETY: `uts` is a valid, writable `utsname` that lives for the duration of the call.
        if unsafe { libc::uname(&mut uts) } == 0 {
            // SAFETY: on success `uname` filled `release` with a NUL-terminated string inside `uts`, which outlives the borrow.
            return unsafe { std::ffi::CStr::from_ptr(uts.release.as_ptr()) }
                .to_string_lossy()
                .into_owned();
        }
    }
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

fn terminal_with(getenv: impl Fn(&str) -> Option<String>) -> String {
    let terminal = ["TERM_PROGRAM", "TERM", "COLORTERM"]
        .iter()
        .filter_map(|key| {
            getenv(key)
                .filter(|value| !value.is_empty())
                .map(|value| format!("{key}={value}"))
        })
        .collect::<Vec<_>>()
        .join(", ");
    if terminal.is_empty() {
        "Unavailable: terminal environment variables are not set".to_string()
    } else {
        terminal
    }
}

fn report_content(
    version: &str,
    channel: &str,
    plugins: &[String],
    log_dir: &std::path::Path,
) -> String {
    let terminal = terminal_with(|key| std::env::var(key).ok());
    let shell = std::env::var("SHELL")
        .or_else(|_| std::env::var("ComSpec"))
        .or_else(|_| std::env::var("COMSPEC"))
        .unwrap_or_else(|_| "Unavailable: shell environment variable is not set".into());
    let mut sorted = plugins.to_vec();
    sorted.sort();
    [
        REPORT_CONTENT.to_string(),
        String::new(),
        "## Runtime Diagnostics Snapshot".into(),
        String::new(),
        "These values were captured when the built-in report skill was registered. Verify them before publishing.".into(),
        String::new(),
        format!("- opencode version: {version}"),
        format!("- install/channel: {channel}"),
        format!(
            "- OS: {} {} ({} {}{})",
            os_type(),
            os_release(),
            crate::instructions::js_platform(),
            arch(),
            if emulated_on_arm64() { ", emulated on ARM64" } else { "" }
        ),
        format!("- Terminal: {terminal}"),
        format!("- Shell: {shell}"),
        format!("- Active plugins: {}", if sorted.is_empty() { "None found in config".to_string() } else { sorted.join(", ") }),
        format!("- Log directory: {}", log_dir.display()),
    ]
    .join("\n")
}

/// All skills for a location, later sources replacing earlier ones by id (without plugins; see
/// `Plugins::skills`).
pub async fn list(location: &Location, global: &oc_util::Global, version: &str) -> Vec<Skill> {
    with_configured(builtin(location, global, version), location, global).await
}

/// The built-in skills (`opencode.skill`, a `pre` internal plugin).
pub fn builtin(location: &Location, global: &oc_util::Global, version: &str) -> Vec<Skill> {
    builtin_with(version, &configured_plugins(location), &global.log)
}

/// The configured plugin targets the report skill lists (`configuredPlugins`).
pub fn configured_plugins(location: &Location) -> Vec<String> {
    oc_config::fold::plugins(&location.entries)
        .iter()
        .map(|p| {
            serde_json::to_value(p)
                .ok()
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v["package"].as_str().map(str::to_string))
                })
                .unwrap_or_default()
        })
        .collect()
}

/// The built-in skills with the report skill's diagnostics captured for `plugins`: upstream captures them when
/// the `opencode.skill` plugin registers the skill (its activation), not on every read.
pub fn builtin_with(version: &str, plugins: &[String], log_dir: &std::path::Path) -> Vec<Skill> {
    let mut out: Vec<Skill> = Vec::new();
    for (id, name, description, path, content) in [
        (
            "opencode",
            "OpenCode",
            OPENCODE_DESCRIPTION,
            "skill://opencode/SKILL.md",
            OPENCODE_CONTENT.to_string(),
        ),
        (
            "report",
            "Report",
            REPORT_DESCRIPTION,
            "skill://report/SKILL.md",
            report_content(version, oc_util::version::CHANNEL, plugins, log_dir),
        ),
    ] {
        out.push(Skill {
            id: id.into(),
            name: name.into(),
            description: Some(description.into()),
            autoinvoke: None,
            path: PathBuf::from(path),
            content,
            files: Vec::new(),
        });
    }
    out
}

/// The built-in Code Mode agents skill added by `opencode.tool.codemode-agents` when the feature flag is enabled.
pub fn codemode_agents() -> Skill {
    Skill {
        id: "codemode-agents".into(),
        name: "Code Mode agents".into(),
        description: Some("Read before writing a Code Mode script that calls agent(), agent.start() or llm(): the full API, schemas, and patterns for fanning work out, verifying it and combining the results.".into()),
        autoinvoke: None,
        path: PathBuf::from("skill://codemode-agents/SKILL.md"),
        content: include_str!("../../../assets/skills/codemode-agents.md")
            .trim_end_matches('\n')
            .to_string(),
        files: Vec::new(),
    }
}

/// The built-in `browser` skill that the `opencode.browser` plugin adds (plugin-browser/src/skill.ts).
/// Every agent denies it until a desktop browser attaches, so the model never sees it in the CLI.
pub fn browser() -> Skill {
    Skill {
        id: "browser".into(),
        name: "Browser".into(),
        description: Some(BROWSER_DESCRIPTION.into()),
        autoinvoke: None,
        path: PathBuf::from("skill://browser/SKILL.md"),
        content: BROWSER_CONTENT.trim_end_matches('\n').to_string(),
        files: Vec::new(),
    }
}

/// Adds `skill` like the skill editor's `add` (a `Map.set`): an existing id is replaced in place.
pub fn add(skills: &mut Vec<Skill>, skill: Skill) {
    match skills.iter_mut().find(|s| s.id == skill.id) {
        Some(existing) => *existing = skill,
        None => skills.push(skill),
    }
}

/// Applies the compatibility roots and configured skill sources (`post` internal plugins) after
/// `skills`, later ids replacing earlier ones.
pub async fn with_configured(
    skills: Vec<Skill>,
    location: &Location,
    global: &oc_util::Global,
) -> Vec<Skill> {
    with_sources(skills, location, global, true, true).await
}

/// [`with_configured`] with the compatibility roots (`opencode.config.compatibility`) and the
/// configured sources (`opencode.config.skill`) individually enabled.
pub async fn with_sources(
    skills: Vec<Skill>,
    location: &Location,
    global: &oc_util::Global,
    compat: bool,
    config: bool,
) -> Vec<Skill> {
    let home = &global.home;
    let mut out: IndexMap<String, Skill> = IndexMap::new();
    for s in skills {
        out.insert(s.id.clone(), s);
    }
    // Compatibility roots register before config sources, so configured skills win (`plugin/internal.ts`).
    let (claude, agents) = location.sources.compatibility();
    for s in oc_config::sources::compatibility_skills(&claude, &agents)
        .into_iter()
        .filter(|_| compat)
    {
        out.insert(s.id.clone(), s);
    }
    let sources = if config {
        oc_config::sources::skill_sources(&location.entries, home, &location.directory)
    } else {
        vec![]
    };
    for source in sources {
        let dirs = match source {
            SkillSource::Directory { path } => vec![path],
            SkillSource::Url { url } => {
                crate::skills::discovery::pull_cached(&global.cache, &url).await
            }
        };
        for path in dirs {
            let Ok(dir) = oc_util::fs::canonicalize(&path) else {
                continue;
            };
            for s in oc_config::sources::scan_skills(&dir) {
                out.insert(s.id.clone(), s);
            }
        }
    }
    out.into_values().collect()
}

/// Under emulation on Windows ARM64, `os.arch()` reads x64 but `PROCESSOR_IDENTIFIER` still names the
/// ARM host.
fn emulated_on_arm64() -> bool {
    cfg!(windows)
        && arch() == "x64"
        && std::env::var("PROCESSOR_IDENTIFIER").is_ok_and(|p| p.starts_with("ARM"))
}

#[cfg(test)]
mod tests {
    use super::{codemode_agents, terminal_with};

    #[test]
    fn codemode_agents_skill_matches_the_v246_builtin_metadata() {
        let skill = codemode_agents();
        assert_eq!(skill.id, "codemode-agents");
        assert_eq!(skill.name, "Code Mode agents");
        assert_eq!(
            skill.path,
            std::path::PathBuf::from("skill://codemode-agents/SKILL.md")
        );
        assert!(skill.content.contains("agent.start()"));
        assert!(skill.content.contains("llm()"));
        assert!(skill.content.contains("Schemas"));
    }

    #[test]
    fn report_terminal_omits_empty_environment_values() {
        let terminal = terminal_with(|key| match key {
            "TERM" => Some("dumb".into()),
            "COLORTERM" => Some(String::new()),
            _ => None,
        });
        assert_eq!(terminal, "TERM=dumb");
    }

    #[test]
    fn report_terminal_uses_unavailable_when_all_values_are_empty() {
        let terminal = terminal_with(|_| Some(String::new()));
        assert_eq!(
            terminal,
            "Unavailable: terminal environment variables are not set"
        );
    }
}

//! Feature flags (`schema/src/config/flag.ts`, `core/src/flag/resolve.ts`, 2.4.1): one registry of experimental
//! features, each read with [`enabled`]. A flag is on in local and dev builds and off in released ones;
//! `experimental.<key>` in config and `OPENCODE_FLAGS` override that, and `OPENCODE_FLAGS=all` or
//! `experimental.all_flags: true` turn every flag on except the opt-in-only ones ([`OPT_IN_ONLY`]), which must be
//! named and are off by default on every channel. Local-only flags ([`LOCAL_ONLY`]) stay off outside local and dev
//! builds whatever the environment or config say; opencode-rs is a release-channel build, so they never turn on.
//!
//! 2.4.1 removed the `automations`, `video_generate` and `mcp_events` flags (and the `schedules` alias) because those
//! features are on by default there. Automations read the top-level `automations` setting
//! (`oc_core::automation::settings_of`), video generation follows its config setting, and MCP Events are enabled by
//! default when a server negotiates support.

use indexmap::IndexMap;

use crate::schema::Entry;

/// The `OPENCODE_FLAGS` entry that enables all flags except opt-in-only flags, as in `all,-media_blob`. It is not a
/// flag key.
pub const WILDCARD: &str = "all";

/// Every feature flag, by key, with what it turns on (`ConfigFlag.registry`, in its order).
pub const REGISTRY: &[(&str, &str)] = &[
    (
        "todo",
        "Enable the experimental todowrite tool. Off by default in every build, including local and dev; opt in with OPENCODE_FLAGS=todo or experimental.todo: true.",
    ),
    (
        "media_blob",
        "Store new session media once in a deduplicated blob table instead of inline in every message row.",
    ),
    (
        "session_asset",
        "List the images, videos, audio and documents a session shows at GET /api/experimental/session/:sessionID/asset, from a server-side index that session.asset.* events keep current.",
    ),
    (
        "artifacts",
        "Enable experimental artifacts backed by pluggable providers.",
    ),
    (
        "console_watches",
        "Watch Slack threads, GitHub pull requests, issues, commits and Actions runs, and the workspace's MCP servers' events through OpenCode Console, and wake sessions when they change.",
    ),
    (
        "model_promotions",
        "Send a model's promotion from models.dev with it (free, or a share off its price until a day), for the model picker to show what's on offer.",
    ),
    (
        "model_speeds",
        "Offer a model's faster and slower service tiers (fast, flex…) as speeds of that model: one entry in the model picker with a speed selector, instead of a separate entry per tier such as gpt-5.5-fast.",
    ),
    (
        "full_codemode",
        "Enable the full Code Mode work in progress.",
    ),
    (
        "codemode_wait",
        "Offer the wait tool for background jobs. Requires full Code Mode and explicit opt-in on every channel.",
    ),
    (
        "subagent_join",
        "Let subagent work join before it reports: mark a shell persistent to keep it running after its session reports, and stop offering the wait tool.",
    ),
    (
        "codemode_repl",
        "Keep Code Mode top-level declarations alive across execute calls within a session, persisted to SQLite with lazy unloading of cold bindings. Requires full_codemode.",
    ),
    (
        "codemode_shell_timeout",
        "Give the shell tool in Code Mode a `timeout` (default 10 minutes, max 2 hours) that stops the command and returns its output so far with `timedOut: true`, instead of letting it run until it exits.",
    ),
    (
        "codemode_agents",
        "Let Code Mode scripts start subagents with agent() and make single model calls with llm(), each optionally returning a value checked against a schema, so one script can fan work out, verify it and combine the results.",
    ),
    (
        "machines",
        "Let a tool path name a machine, as in gpu:/work/train.py, and act on that machine's files and processes.",
    ),
    (
        "home_memory",
        "Give sessions a shared global memory/, docs/ and scripts/ workspace the agent can use freely, tidied by a daily maintenance session that reads recent conversations across projects.",
    ),
    (
        "project_overlay",
        "Load a personal config dir for each project from ~/.config/opencode/project/<project-id>/, read like an extra .opencode dir that ranks above the repo's own.",
    ),
    (
        "opencode_api",
        "Let Code Mode scripts call the OpenCode HTTP API with fetch(\"opencode:///api/...\"), in-process and already signed in, with calls checked as the equivalent opencode api shell command. On by default in local and dev builds and unavailable in releases.",
    ),
    (
        "idle_compaction",
        "Prepare a summary for idle sessions with at least 200k input tokens before the prompt cache expires and use it on a cold resume. Off by default in every build.",
    ),
    (
        "compaction_jobs",
        "List a session's subagents, with their session IDs, and its running background jobs in its compaction checkpoints, so the agent can still continue or account for them after compacting.",
    ),
    (
        "sqlite_fts",
        "Build an SQLite full-text index of session titles and message text in the background, and enable the opencode.session.search and opencode.session.read tools. The index covers every session in the database and starts while any loaded location enables it; SQLite keeps it current from then on, also after this is turned off.",
    ),
    (
        "portkey",
        "Offer Portkey in /connect and load the models a Portkey API key can use from its Model Catalog, with limits, capabilities and prices from models.dev.",
    ),
    (
        "bifrost",
        "Offer Bifrost in /connect and load the models a Bifrost virtual key can use from the gateway, with its limits and prices and capabilities from models.dev.",
    ),
    (
        "identity_status",
        "Report a provider that signs in through an OpenID Connect identity as needing a sign-in while nobody is signed in to that identity, before the first sign-in and after signing out, so /connect and the desktop app ask for one.",
    ),
    (
        "browser_stream_tunnel",
        "Stream remote desktop browser TCP traffic over one prewarmed, ticket-authenticated binary WebSocket per live browser attachment instead of per-chunk RPC.",
    ),
    (
        "rich_media",
        "In the TUI, show videos inline, in a fullscreen viewer and in picture-in-picture, and attach videos to prompts.",
    ),
    (
        "mcp_apps",
        "Show MCP Apps (the io.modelcontextprotocol/ui extension) in the desktop app: the interactive view an MCP server attaches to a tool draws in a sandboxed frame under the call, and can call that server's tools with the session's permissions. Tools the server shows only to its app are hidden from the model.",
    ),
    (
        "no_project",
        "Start desktop sessions without choosing a project, each in its own persistent working directory.",
    ),
    (
        "sidebar_multi_select",
        "In the desktop and web app sidebar, select several sessions or tabs with shift-click and cmd/ctrl-click and act on them together: archive, delete, pin, mute, mark read, regenerate titles and close tabs.",
    ),
    (
        "env_secrets",
        "Store write-only environment secrets, inject them into shell commands and scrub them from tool output. Off by default in every build, including local and dev; opt in with OPENCODE_FLAGS=env_secrets or experimental.env_secrets: true.",
    ),
];

/// `ConfigFlag.optInOnly`: flags that `all` and `all_flags` skip, off by default on every channel.
pub const OPT_IN_ONLY: &[&str] = &[
    "todo",
    "codemode_wait",
    "env_secrets",
    "model_speeds",
    "idle_compaction",
];

/// `ConfigFlag.localOnly`: flags that stay off outside local and dev builds, whatever `OPENCODE_FLAGS` or config say.
pub const LOCAL_ONLY: &[&str] = &["opencode_api"];

/// The description of `experimental.<key>` in the config schema (`ConfigExperimental.Info`): the registry's, with
/// the build-default note on flags that are neither opt-in-only nor local-only.
pub fn schema_description(key: &str) -> Option<String> {
    let (_, description) = REGISTRY.iter().find(|(k, _)| *k == key)?;
    Some(if OPT_IN_ONLY.contains(&key) || LOCAL_ONLY.contains(&key) {
        description.to_string()
    } else {
        format!("{description} Defaults to on in local and dev builds and off in releases.")
    })
}

/// Where a flag's value came from, highest priority first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Env,
    Config,
    Default,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Env => "env",
            Source::Config => "config",
            Source::Default => "default",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub enabled: bool,
    pub source: Source,
}

/// Any other channel, such as a release or a branch preview build, keeps flags off so none turns on by accident.
fn on_by_default(channel: &str) -> bool {
    channel == "local" || channel == "dev"
}

/// `OPENCODE_FLAGS`, a comma-separated list such as `artifacts,-media_blob`: `key` on, `-key` off.
fn overrides_of(overrides: Option<&str>) -> IndexMap<&str, bool> {
    let mut env: IndexMap<&str, bool> = IndexMap::new();
    for item in overrides
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match item.strip_prefix('-') {
            Some(key) => env.insert(key, false),
            None => env.insert(item, true),
        };
    }
    env
}

/// One flag's state (see [`resolve`]).
fn state(entries: &[Entry], channel: &str, env: &IndexMap<&str, bool>, key: &str) -> State {
    if LOCAL_ONLY.contains(&key) && !on_by_default(channel) {
        return State {
            enabled: false,
            source: Source::Default,
        };
    }
    let all = env.get(WILDCARD) == Some(&true);
    let experimental = crate::fold::experimental(entries);
    let all_flags = crate::fold::latest(entries, |i| {
        i.experimental.as_ref().and_then(|e| e.all_flags.as_ref())
    }) == Some(&true);
    let opt_in_only = OPT_IN_ONLY.contains(&key);
    let override_ = env
        .get(key)
        .copied()
        .or((all && !opt_in_only).then_some(true));
    let configured = experimental
        .and_then(|e| e.flag(key))
        .or((all_flags && !opt_in_only).then_some(true));
    match (override_, configured) {
        (Some(enabled), _) => State {
            enabled,
            source: Source::Env,
        },
        (None, Some(enabled)) => State {
            enabled,
            source: Source::Config,
        },
        (None, None) => State {
            enabled: !opt_in_only && on_by_default(channel),
            source: Source::Default,
        },
    }
}

/// `FlagResolve.resolve`: `OPENCODE_FLAGS` (`key` or `-key`, then `all`), then `experimental.<key>` from the
/// highest-priority document that sets `experimental`, then `all_flags: true` from the highest-priority document that
/// sets `all_flags` (`false` falls through rather than turning flags off), then on for local and dev builds.
/// Opt-in-only flags skip both wildcards and default to off; local-only flags are off outside local and dev builds.
pub fn resolve(
    entries: &[Entry],
    channel: &str,
    overrides: Option<&str>,
) -> IndexMap<&'static str, State> {
    let env = overrides_of(overrides);
    REGISTRY
        .iter()
        .map(|(key, _)| (*key, state(entries, channel, &env, key)))
        .collect()
}

/// [`resolve`] for one key of the registry; `None` for any other key.
pub fn resolve_key(
    entries: &[Entry],
    channel: &str,
    overrides: Option<&str>,
    key: &str,
) -> Option<State> {
    let known = REGISTRY.iter().any(|(k, _)| *k == key);
    known.then(|| state(entries, channel, &overrides_of(overrides), key))
}

/// `Flag.enabled(key)` with this build's channel and the process's `OPENCODE_FLAGS`.
pub fn enabled(entries: &[Entry], key: &str) -> bool {
    let overrides = std::env::var("OPENCODE_FLAGS").ok();
    resolve_key(
        entries,
        oc_util::version::CHANNEL,
        overrides.as_deref(),
        key,
    )
    .is_some_and(|s| s.enabled)
}

#[cfg(test)]
mod tests;

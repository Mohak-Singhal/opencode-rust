//! The environment `claude` runs under: isolation variables and the base environment.

use std::collections::BTreeMap;

/// Claude Code features that duplicate opencode's. opencode's version wins.
pub const ISOLATION_ENV: [(&str, &str); 12] = [
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("DISABLE_AUTO_COMPACT", "1"),
    ("CLAUDE_CODE_ENABLE_AWAY_SUMMARY", "0"),
    ("ENABLE_TOOL_SEARCH", "false"),
    ("CLAUDE_CODE_DISABLE_ADVISOR_TOOL", "1"),
    ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
    ("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1"),
    // Raised so opencode's own truncation applies instead
    ("MAX_MCP_OUTPUT_TOKENS", "200000"),
    // OpenCode changes the system prompt and tools mid-session (agent switches, instruction edits). Without this,
    // the agent CLI replays thinking bound to the old prompt and the API rejects the request (2.3.0).
    ("CLAUDE_CODE_POLISHED_DEWDROP", "drop"),
    // The SDK's default `sdk-ts` label uses the 5-hour plan limit about 1.8x faster (2.4.1). It replaces any label
    // inherited from the shell.
    ("CLAUDE_CODE_ENTRYPOINT", "opencode"),
    // Claude Code turns its scratchpad off only for sdk-* entrypoints, so the label above turns it back on;
    // disable it explicitly so Claude uses OpenCode's temporary directory instruction instead.
    ("CLAUDE_CODE_DISABLE_ARTIFACT", "1"),
];

/// Removed from the environment: `CLAUDE_CODE_SIMPLE` skips OAuth, `CLAUDE_CODE_EFFORT_LEVEL` would
/// override OpenCode's live effort, `MCP_TOOL_TIMEOUT` caps every OpenCode tool call.
pub const ISOLATION_REMOVED: [&str; 3] = [
    "CLAUDE_CODE_SIMPLE",
    "CLAUDE_CODE_EFFORT_LEVEL",
    "MCP_TOOL_TIMEOUT",
];

/// `{...io.env(), ...connection, ...ISOLATION_ENV}`.
pub fn base_env(
    process: BTreeMap<String, String>,
    connection: &[(String, String)],
) -> BTreeMap<String, String> {
    let mut env = process;
    for (k, v) in connection {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in ISOLATION_ENV {
        env.insert(k.into(), v.into());
    }
    for k in ISOLATION_REMOVED {
        env.remove(k);
    }
    env
}

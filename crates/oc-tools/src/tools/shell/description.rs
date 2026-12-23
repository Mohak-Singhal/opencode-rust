//! Tool description, timeout wording and the default timeouts.

use crate::shell::select;
use crate::tool::ToolDefinition;
use serde_json::{Value, json};

pub const DEFAULT_TIMEOUT_MS: u64 = 2 * 60 * 1_000;
/// The default timeout of a `tools.shell` call in a Code Mode program (`full_codemode`, 2.3.1 #64335).
pub const CODE_MODE_TIMEOUT_MS: u64 = 10 * 60 * 1_000;
/// Maximum structured shell output exposed inside a Code Mode script (`shell.ts` `CODEMODE_MAX_BYTES`).
pub const CODE_MODE_MAX_BYTES: usize = 1024 * 1024;
/// How long a call the user interrupted waits for its stopped command to exit before settling with the output so
/// far (`INTERRUPT_WAIT`).
pub const INTERRUPT_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

pub const BACKGROUND_INSTRUCTION: &str = "You will be notified automatically when the command finishes. The notification will include the command's output. Unless the user explicitly asks otherwise, DO NOT poll for completion, even if you need the final result to continue. Repeatedly sleeping and reading or searching the output file is polling, not useful work. You may read the current output if it lets you do useful work now, but do not repeatedly check it while waiting for the command to finish. Keep working on anything that does not depend on the result. If you have nothing else to do, end your response; you will be resumed automatically when the command finishes.";

pub(super) fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

/// Tool description; `shell` is `ShellSelect.name(compatShell)` after the session hook.
pub fn description(shell: Option<&str>) -> String {
    description_for(shell, false)
}

/// [`description`] for the direct tool or, with `code_mode`, for `tools.shell` (`full_codemode`), which has no
/// background parameter.
pub fn description_for(shell: Option<&str>, code_mode: bool) -> String {
    let mut parts = vec!["Execute a shell command and return its output.".to_string()];
    if let Some(shell) = shell {
        parts.push(format!("Commands run on {} using {shell}.", os_name()));
    }
    parts.extend(
        [
            "Quote file paths containing spaces or special characters.",
            "Prefer dedicated tools over shell commands when possible.",
            "When output is large, the full result is saved to a file and a truncated preview is returned.",
            "Rely on automatic truncation unless filtering the output is more useful.",
            "Commands still running after their timeout move to the background.",
        ]
        .map(String::from),
    );
    // Code Mode has no background parameter.
    if !code_mode {
        parts.push(
            "Background commands return immediately, and you will be notified when they complete."
                .into(),
        );
    }
    parts.push(
        "The current session ID is available in the OPENCODE_SESSION_ID environment variable."
            .into(),
    );
    parts.join(" ")
}

/// The input and output schemas of `tools.shell` (`CodeModeInput`): no `background`, and the timeout's default is
/// [`CODE_MODE_TIMEOUT_MS`].
pub fn code_mode_definition() -> ToolDefinition {
    code_mode_definition_for(None)
}

/// The full Code Mode variant names the actual selected shell, exactly as TS `description(shellName, true)`.
pub fn code_mode_definition_for(shell: Option<&str>) -> ToolDefinition {
    // The Code Mode catalog is composed without a per-request DefinitionContext. Resolve the
    // shell as upstream `ShellSelect.name(compatibleShell)` does, rather than omitting it.
    let fallback;
    let shell = match shell {
        Some(shell) => select::name(shell),
        None => {
            fallback = select::resolve(select::Priority::Compat, None, None);
            select::name(&fallback)
        }
    };
    let mut definition = crate::tools::definition(
        "shell",
        description_for(Some(&shell), true),
        include_str!("../../../schemas/shell.json"),
    );
    if let Some(properties) = definition
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
    {
        properties.shift_remove("background");
        if let Some(timeout) = properties.get_mut("timeout") {
            timeout["description"] = json!(timeout_description(CODE_MODE_TIMEOUT_MS));
        }
    }
    definition
}

pub(super) fn timeout_description(foreground: u64) -> String {
    format!(
        "Optional timeout in milliseconds (default {foreground}). When it expires, a foreground command moves to the background and a background command is stopped."
    )
}

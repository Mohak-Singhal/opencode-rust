//! Working-directory validation and permission checks for commands the scanner cannot analyze.

use crate::shell::parse;
use crate::tool::{ErrorCause, ToolContext, ToolError, meta};
use serde_json::json;

/// Approval can outlive the directory, so validate it immediately before spawning.
pub(super) fn working_directory(path: &std::path::Path) -> Result<(), String> {
    let abs = path.to_string_lossy();
    match std::fs::metadata(path) {
        Err(_) => Err(format!("Working directory does not exist: {abs}")),
        Ok(m) if !m.is_dir() => Err(format!("Working directory is not a directory: {abs}")),
        Ok(_) => Ok(()),
    }
}

/// `ShellPermissions.UnverifiableError`'s message.
pub fn unverifiable_message(reason: &str) -> String {
    format!(
        "Portable shell scanner cannot analyze command: {reason}. A shell deny rule is configured and the command cannot be checked against it; rewrite it without eval or other dynamic execution."
    )
}

/// A command the scanner can't analyze (2.4.1, #65269). With any shell deny rule it fails, since its subcommands
/// can't be checked against the rule. Otherwise it may reach any directory, so only rules allowing every directory
/// settle `external_directory`, and the whole command is asked as one `shell` resource; neither approval is saved as
/// a pattern.
pub(super) async fn unanalyzable(
    ctx: &ToolContext,
    command: &str,
    opaque: &parse::OpaqueError,
    leaf: &str,
) -> Result<(), ToolError> {
    let rules = ctx.host.permission_rules(&ctx.session_id, &ctx.agent).await;
    if rules.iter().any(|rule| {
        rule.effect == oc_schema::types::Effect::Deny
            && crate::util::wildcard::matches("shell", &rule.action)
    }) {
        return Err(ToolError::with_cause(
            leaf,
            ErrorCause::Error(unverifiable_message(&opaque.reason)),
        ));
    }
    crate::tools::assert(ctx, "external_directory", vec!["*".into()], None, None)
        .await
        .map_err(crate::tools::perm(leaf))?;
    crate::tools::assert(
        ctx,
        "shell",
        vec![command.to_string()],
        None,
        Some(meta(vec![("reason", json!(opaque.reason))])),
    )
    .await
    .map_err(crate::tools::perm(leaf))
}

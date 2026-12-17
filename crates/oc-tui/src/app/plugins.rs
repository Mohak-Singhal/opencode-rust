use super::{App, Route};
use crate::ui::dialog::{
    Action, Body, DIALOG_INSET, Dialog, Footer, FooterItem, Opt, Select, Size, TextDialog,
};
use crate::ui::text::*;
use crate::util::locale;
use serde_json::{Value, json};
/// opencode-rs's built-in features, as upstream's built-in TUI plugins (without the plugin manager itself,
/// and without `opencode.latex` and `opencode.merman`, which opencode-rs does not have).
pub const BUILTINS: &[&str] = &[
    "opencode.btw",
    "opencode.diffs",
    "opencode.home.footer",
    "opencode.notifications",
    "opencode.prompt.footer",
    "opencode.sidebar.context",
    "opencode.sidebar.footer",
    "opencode.sidebar.limit",
    "opencode.sidebar.mcp",
    "opencode.sidebar.todo",
    "opencode.stats",
];
/// Dialog state (`PluginsDialog` signals).
#[derive(Clone, Debug, Default)]
pub struct PluginsState {
    /// `plugin.list` for the location; `None` while loading.
    pub server: Option<Vec<Value>>,
    pub show_internal: bool,
    pub checking: bool,
    /// Keys of server plugins being updated.
    pub pending: Vec<String>,
    pub focused: Option<String>,
}
#[derive(Clone, Debug)]
enum Entry {
    Tui {
        key: String,
        id: String,
        active: bool,
    },
    Server {
        key: String,
        internal: bool,
        plugin: Value,
    },
}
impl Entry {
    fn key(&self) -> &str {
        match self {
            Entry::Tui { key, .. } | Entry::Server { key, .. } => key,
        }
    }
    fn internal(&self) -> bool {
        match self {
            Entry::Tui { .. } => true,
            Entry::Server { internal, .. } => *internal,
        }
    }
    fn status(&self) -> String {
        match self {
            Entry::Tui { active, .. } => (if *active { "active" } else { "inactive" }).into(),
            Entry::Server { plugin, .. } => plugin
                .pointer("/state/status")
                .and_then(|s| s.as_str())
                .unwrap_or("active")
                .into(),
        }
    }
    fn package(&self) -> Option<&Value> {
        match self {
            Entry::Server { plugin, .. } => plugin
                .get("source")
                .filter(|s| s.get("type").and_then(|t| t.as_str()) == Some("package")),
            _ => None,
        }
    }
    fn outdated(&self) -> bool {
        self.package().and_then(|p| p.get("outdated")) == Some(&Value::Bool(true))
    }
    fn error(&self) -> Option<String> {
        match self {
            Entry::Server { plugin, .. } if self.status() == "failed" => Some(
                plugin
                    .pointer("/state/error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("")
                    .to_string(),
            ),
            _ => None,
        }
    }
    fn error_ref(&self) -> Option<String> {
        match self {
            Entry::Server { plugin, .. } if self.status() == "failed" => plugin
                .pointer("/state/ref")
                .and_then(|e| e.as_str())
                .map(str::to_string),
            _ => None,
        }
    }
}
/// `displayVersion`: a commit hash shows its first 7 characters.
fn display_version(v: &str) -> String {
    let hash = (v.len() == 40 || v.len() == 64) && v.bytes().all(|b| b.is_ascii_hexdigit());
    if hash {
        v[..7].to_string()
    } else {
        v.to_string()
    }
}
/// `errorDetails`: the copied text and the investigation prompt.
pub fn error_details(
    title: &str,
    error: &str,
    context: Option<&str>,
    reference: Option<&str>,
) -> (String, String) {
    let mut parts = vec![title.to_string()];
    if let Some(c) = context {
        parts.push(c.to_string());
    }
    parts.push(format!("Error: {error}"));
    if let Some(r) = reference {
        parts.push(format!("Reference: {r}"));
    }
    let text = parts.join("\n");
    let mut prompt = vec![
        "Investigate why this OpenCode component failed in the current project.".to_string(),
        text.clone(),
    ];
    if let Some(r) = reference {
        prompt.push(format!(
            "Find the server log entry matching reference {r} and inspect its original cause. If the server logs are not accessible from this session, say so and ask for the matching log entry; do not infer the cause from the reference alone."
        ));
    }
    prompt.push("Inspect the relevant project and global OpenCode configuration, startup or loading behavior, required environment variables or credentials, dependencies, and logs. Identify the root cause and recommend a fix. Do not expose credentials.".to_string());
    (text, prompt.join("\n\n"))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_details() {
        assert_eq!(display_version("1.2.3"), "1.2.3");
        assert_eq!(display_version(&"a".repeat(40)), "aaaaaaa");
        let (text, prompt) = error_details(
            "Server plugin error",
            "boom",
            Some("Plugin: x"),
            Some("ref_1"),
        );
        assert_eq!(
            text,
            "Server plugin error\nPlugin: x\nError: boom\nReference: ref_1"
        );
        assert!(prompt.starts_with("Investigate why this OpenCode component failed in the current project.\n\nServer plugin error"));
        assert!(prompt.contains("matching reference ref_1"));
    }
}
mod split1;

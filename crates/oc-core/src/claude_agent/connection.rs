//! The provider's connection environment and Claude config directories.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::js;

/// `ClaudeQueryOptions.connectionEnv`: the provider's settings, headers and body as Claude Code environment.
pub fn connection_env(
    settings: Option<&serde_json::Map<String, Value>>,
    headers: Option<&Value>,
    body: Option<&Value>,
) -> Vec<(String, String)> {
    let mut env = vec![];
    let get = |k: &str| settings.and_then(|s| s.get(k));
    for (key, name) in [
        ("baseURL", "ANTHROPIC_BASE_URL"),
        ("apiKey", "ANTHROPIC_API_KEY"),
        ("authToken", "ANTHROPIC_AUTH_TOKEN"),
    ] {
        if let Some(Value::String(v)) = get(key) {
            env.push((name.to_string(), v.clone()));
        }
    }
    for (key, name) in [
        ("headerTimeout", "API_TIMEOUT_MS"),
        ("chunkTimeout", "CLAUDE_STREAM_IDLE_TIMEOUT_MS"),
    ] {
        if let Some(n) = get(key).and_then(Value::as_f64) {
            env.push((name.to_string(), js::number(n)));
        }
    }
    if let Some(setting) = get("configDir") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let cwd = std::env::current_dir().ok();
        if let Some(dir) = config_dirs(setting, home.as_deref(), cwd.as_deref()).first() {
            env.push(("CLAUDE_CONFIG_DIR".into(), dir.clone()));
        }
    }
    let lines: Vec<String> = headers
        .and_then(Value::as_object)
        .map(|h| {
            h.iter()
                .map(|(k, v)| {
                    format!(
                        "{k}: {}",
                        v.as_str()
                            .map(String::from)
                            .unwrap_or_else(|| oc_ai::json::js_string(v))
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    if !lines.is_empty() {
        env.push(("ANTHROPIC_CUSTOM_HEADERS".into(), lines.join("\n")));
    }
    if let Some(body) = body.and_then(Value::as_object).filter(|b| !b.is_empty()) {
        env.push((
            "CLAUDE_CODE_EXTRA_BODY".into(),
            js::stringify(&Value::Object(body.clone())),
        ));
    }
    env
}

/// Resolve Claude's config directories like Node `path.resolve`, including the `~/` form which Claude Code itself
/// does not expand. The order is retained because callers use it as account rotation order.
pub fn config_dirs(value: &Value, home: Option<&Path>, cwd: Option<&Path>) -> Vec<String> {
    let items: Vec<&Value> = value
        .as_array()
        .map(|items| items.iter().collect())
        .unwrap_or_else(|| vec![value]);
    items
        .into_iter()
        .filter_map(Value::as_str)
        .map(|item| {
            let expanded = if let Some(rest) = item.strip_prefix("~/") {
                home.map(|home| home.join(rest))
                    .unwrap_or_else(|| PathBuf::from(item))
            } else {
                PathBuf::from(item)
            };
            let absolute = if expanded.is_absolute() {
                expanded
            } else {
                cwd.unwrap_or_else(|| Path::new("/")).join(expanded)
            };
            normalize_absolute(&absolute).to_string_lossy().into_owned()
        })
        .collect()
}

fn normalize_absolute(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

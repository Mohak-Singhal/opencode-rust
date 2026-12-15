//! Plugin installation (split from `plugin` for size): entrypoint
//! resolution, config writes, and the add/remove commands.

use std::path::Path;

use oc_config::jsonc_edit::{self, ModifyOptions, Segment};
use oc_util::Global;
use serde_json::Value;

use super::super::mcp::resolve_config_path;
use super::is_installable;
use crate::cli::parse::Input;
use crate::term::{EOL, write_stdout};

/// `Host.resolve(installed)`: the package's `server` (then root) and `tui` entrypoints, resolved
/// with Bun's module resolution from the installed package directory.
pub(super) async fn resolve_entrypoints(
    bun: &Path,
    installed: &oc_plugin::Installed,
) -> anyhow::Result<Entrypoints> {
    const SCRIPT: &str = r#"
const [directory, given] = process.argv.slice(-2)
const path = require("node:path")
const fs = require("node:fs")
// A local directory whose package.json names the package and maps `exports` resolves through them.
const manifest = (() => {
  if (given) return undefined
  try {
    const value = JSON.parse(fs.readFileSync(path.join(directory, "package.json"), "utf8"))
    return value && typeof value === "object" && !Array.isArray(value) ? value : undefined
  } catch { return undefined }
})()
const name = typeof manifest?.name === "string" && manifest.exports !== undefined ? manifest.name : given
const resolve = (specifier) => { try { return Bun.resolveSync(specifier, directory) } catch { return undefined } }
const entry = (subpaths) => {
  for (const subpath of subpaths) {
    const found = resolve(name ? [name, subpath].filter(Boolean).join("/") : path.resolve(directory, subpath || "index"))
    if (found) return found
  }
}
// The app evaluates the GUI bundle as CommonJS text, so a TypeScript source or an ES module is never a GUI entry.
const gui = [name ? entry(["gui-experimental"]) : entry(["gui-experimental.cjs", "gui-experimental.js"])].find((file) => file && /\.c?js$/.test(file))
console.log(JSON.stringify({ server: entry(["server", ""]), tui: entry(["tui"]), gui }))
"#;
    let out = tokio::process::Command::new(bun)
        .args(["-e", SCRIPT, &installed.directory, &installed.name])
        .current_dir(&installed.directory)
        .stdin(std::process::Stdio::null())
        .output()
        .await?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let value: Value =
        serde_json::from_slice(String::from_utf8_lossy(&out.stdout).trim().as_bytes())?;
    let get = |k: &str| value.get(k).and_then(Value::as_str).map(String::from);
    Ok(Entrypoints {
        server: get("server"),
        tui: get("tui"),
        gui: get("gui"),
    })
}

/// `Host.Entrypoints` of an installed package.
pub(super) struct Entrypoints {
    pub(super) server: Option<String>,
    pub(super) tui: Option<String>,
    pub(super) gui: Option<String>,
}

/// `configurationTarget`: the server lists packages with a server or GUI part, and the TUI loads their TUI parts
/// from that list; only a TUI-only package belongs in the TUI's own config.
pub(super) fn configuration_target(e: &Entrypoints) -> Option<&'static str> {
    if e.server.is_some() || e.gui.is_some() {
        Some("server")
    } else if e.tui.is_some() {
        Some("tui")
    } else {
        None
    }
}

/// `writePluginConfig(configPath, spec)`: appends the package to the global config's `plugins`.
fn write_plugin_config(path: &Path, spec: &str) -> anyhow::Result<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".to_string(),
        Err(e) => return Err(e.into()),
    };
    let (parsed, errors) = jsonc_edit::parse(
        &text,
        jsonc_edit::ParseOptions {
            allow_trailing_comma: true,
            ..Default::default()
        },
    );
    let config = match parsed {
        Some(Value::Object(o)) if errors.is_empty() => o,
        _ => anyhow::bail!("Invalid global configuration: {}", path.display()),
    };
    let plugins = match config.get("plugins") {
        None => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => anyhow::bail!("Invalid plugins configuration: {}", path.display()),
    };
    if plugins.iter().any(|p| matches(p, spec)) {
        return Ok(false);
    }
    let mut next = plugins;
    next.push(Value::String(spec.to_string()));
    let updated = jsonc_edit::apply_modify(
        &text,
        &[Segment::Key("plugins".into())],
        Some(&Value::Array(next)),
        &ModifyOptions::formatted(),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = std::path::PathBuf::from(format!("{}.tmp", path.display()));
    let body = if updated.ends_with('\n') {
        updated
    } else {
        format!("{updated}\n")
    };
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

pub async fn add(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let package = input.str("package").unwrap_or_default();
    if !is_installable(&package) {
        anyhow::bail!("Plugin target must be an npm registry package or Git package specifier");
    }
    let bun = oc_plugin::bun::BunResolver::new(global.bin.clone())
        .resolve()
        .await
        .map_err(|e| anyhow::anyhow!(e))?;
    let npm = oc_plugin::npm::Npm::new(&global.cache, global.locks());
    let installed = npm
        .add(&bun, &package)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let entrypoints = resolve_entrypoints(&bun, &installed).await?;
    let target = configuration_target(&entrypoints);
    if target == Some("server") {
        let config_path = resolve_config_path(&global.config);
        let changed = write_plugin_config(&config_path, &package)?;
        if changed {
            write_stdout(&format!(
                "Plugin \"{package}\" installed and added to {}{EOL}",
                config_path.display()
            ));
        } else {
            write_stdout(&format!(
                "Plugin \"{package}\" is already configured in {}{EOL}",
                config_path.display()
            ));
        }
        return Ok(0);
    }
    if target.is_none() {
        anyhow::bail!("Plugin package has no server, GUI, or TUI entrypoint: {package}");
    }
    let cli = oc_config::cli::CliConfig::new(&global.config, &global.state);
    cli.update(|draft| {
        let configured = draft
            .get("plugins")
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|p| matches(p, &package)));
        if configured {
            return;
        }
        let mut plugins = draft
            .get("plugins")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        plugins.push(Value::String(package.clone()));
        if let Some(o) = draft.as_object_mut() {
            o.insert("plugins".into(), Value::Array(plugins));
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("{}", e.cause))?;
    write_stdout(&format!(
        "TUI plugin \"{package}\" installed and added to {}{EOL}",
        oc_config::cli::config::path(&global.config).display()
    ));
    Ok(0)
}

fn matches(entry: &Value, spec: &str) -> bool {
    entry.as_str() == Some(spec) || entry.get("package").and_then(Value::as_str) == Some(spec)
}

/// `removePluginConfig(configPath, spec)`
fn remove_plugin_config(path: &Path, spec: &str) -> anyhow::Result<bool> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let (parsed, errors) = jsonc_edit::parse(
        &text,
        jsonc_edit::ParseOptions {
            allow_trailing_comma: true,
            ..Default::default()
        },
    );
    let config = match parsed {
        Some(Value::Object(o)) if errors.is_empty() => o,
        _ => anyhow::bail!("Invalid global configuration: {}", path.display()),
    };
    let plugins = match config.get("plugins") {
        None => return Ok(false),
        Some(Value::Array(a)) => a.clone(),
        Some(_) => anyhow::bail!("Invalid plugins configuration: {}", path.display()),
    };
    if !plugins.iter().any(|p| matches(p, spec)) {
        return Ok(false);
    }
    let kept: Vec<Value> = plugins.into_iter().filter(|p| !matches(p, spec)).collect();
    let updated = jsonc_edit::apply_modify(
        &text,
        &[Segment::Key("plugins".into())],
        Some(&Value::Array(kept)),
        &ModifyOptions::formatted(),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    let tmp = std::path::PathBuf::from(format!("{}.tmp", path.display()));
    let body = if updated.ends_with('\n') {
        updated
    } else {
        format!("{updated}\n")
    };
    std::fs::write(&tmp, body)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

pub async fn remove(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let package = input.str("package").unwrap_or_default();
    let config_path = resolve_config_path(&global.config);
    let server = remove_plugin_config(&config_path, &package)?;
    let cli = oc_config::cli::CliConfig::new(&global.config, &global.state);
    let info = cli.get().await;
    let tui = info
        .get("plugins")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|p| matches(p, &package)));
    if tui {
        cli.update(|draft| {
            if let Some(Value::Array(a)) = draft.get_mut("plugins") {
                a.retain(|p| !matches(p, &package));
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.cause))?;
    }
    let mut removed = vec![];
    if server {
        removed.push(config_path.display().to_string());
    }
    if tui {
        removed.push(
            oc_config::cli::config::path(&global.config)
                .display()
                .to_string(),
        );
    }
    if removed.is_empty() {
        write_stdout(&format!("Plugin \"{package}\" is not configured{EOL}"));
    } else {
        write_stdout(&format!(
            "Plugin \"{package}\" removed from {}{EOL}",
            removed.join(", ")
        ));
    }
    Ok(0)
}

//! Theme system: built-in/custom theme registry, V1 migration, V2 resolution, the generated
//! `system` theme, syntax styles and light/dark mode handling (spec §6).

pub mod color;
pub mod resolve;
mod syntax;
mod system;
pub mod v1;

pub use color::{Rgba, tint};
pub use resolve::{Mode, Theme};
pub use syntax::{SyntaxStyle, TokenStyle, paste_fg};
pub use system::{TerminalColors, generate_system, terminal_mode};

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

macro_rules! builtin {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../../../assets/themes/", $name, ".json")))),*]
    };
}

/// The 32 registered V1 built-ins (`tui/src/theme/v1.ts:37-70`).
pub const BUILTIN_V1: &[(&str, &str)] = builtin!(
    "aura",
    "ayu",
    "carbonfox",
    "catppuccin",
    "catppuccin-frappe",
    "catppuccin-macchiato",
    "cobalt2",
    "cursor",
    "dracula",
    "everforest",
    "flexoki",
    "github",
    "gruvbox",
    "kanagawa",
    "lucent-orng",
    "material",
    "matrix",
    "mercury",
    "monokai",
    "nightowl",
    "nord",
    "one-dark",
    "orng",
    "osaka-jade",
    "palenight",
    "rosepine",
    "solarized",
    "synthwave84",
    "tokyonight",
    "vercel",
    "vesper",
    "zenburn",
);

/// The V2 default theme (`assets/v2/opencode.json`).
pub const OPENCODE_V2: &str = include_str!("../../../../assets/themes/v2/opencode.json");
/// The palette previously exposed under `opencode` before v2.4.2.
pub const OPENCODE_CLASSIC: &str =
    include_str!("../../../../assets/themes/v2/opencode-classic.json");

pub const DEFAULT_THEME: &str = "opencode";

/// A parsed theme source: always normalized to a V2 document.
#[derive(Clone, Debug)]
pub enum Source {
    Json(Value),
    Generated(Value),
}

fn to_document(name: &str, value: &Value, new_designs: bool) -> anyhow::Result<Value> {
    if value.get("theme").is_some() {
        return if new_designs {
            v1::migrate_v1_new_designs(value)
        } else {
            v1::migrate_v1(value)
        };
    }
    if value.get("base").is_some() {
        return resolve::parse_document(value, name);
    }
    anyhow::bail!("Invalid theme: {name} value is an invalid value")
}

/// Directories searched for custom themes: global config, then each `.opencode` from root to cwd.
pub fn config_directories(cwd: &Path) -> Vec<PathBuf> {
    let mut out = vec![crate::util::paths::config_dir()];
    let mut ancestors: Vec<&Path> = cwd.ancestors().collect();
    ancestors.reverse();
    for a in ancestors {
        let p = a.join(".opencode");
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// Discover `<dir>/themes/*.json` (later directories override earlier ones).
pub fn discover(cwd: &Path) -> anyhow::Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for dir in config_directories(cwd) {
        let themes = dir.join("themes");
        let mut entries = match std::fs::read_dir(&themes) {
            Ok(e) => e
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .collect::<Vec<_>>(),
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.kind() == std::io::ErrorKind::NotADirectory =>
            {
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        entries.sort();
        for path in entries {
            if path.extension().and_then(|e| e.to_str()) != Some("json") || !path.is_file() {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let text = std::fs::read_to_string(&path)?;
            let value: Value = serde_json::from_str(&text)?;
            if value.get("theme").is_none() && value.get("base").is_none() {
                continue;
            }
            out.insert(name, value);
        }
    }
    Ok(out)
}

/// Runtime theme registry and the currently active resolved theme.
pub struct ThemeManager {
    pub active: String,
    /// The requested mode (`store.mode`).
    pub mode: Mode,
    pub lock: Option<Mode>,
    pub new_designs: bool,
    custom: BTreeMap<String, Value>,
    docs: HashMap<String, Value>,
    system: Option<TerminalColors>,
    pub current: Theme,
    /// Load errors waiting to be shown as toasts: (name, message).
    pub errors: Vec<(String, String)>,
    /// Bumped on every resolve of `current` (render caches key on it).
    pub epoch: u64,
}

impl ThemeManager {
    pub fn new(active: Option<&str>, mode: Mode, lock: Option<Mode>) -> Self {
        let mut m = ThemeManager {
            active: active.unwrap_or(DEFAULT_THEME).to_string(),
            mode: lock.unwrap_or(mode),
            lock,
            new_designs: true,
            custom: BTreeMap::new(),
            docs: HashMap::new(),
            system: None,
            current: Theme::default(),
            errors: Vec::new(),
            epoch: 0,
        };
        m.reload();
        m
    }

    pub fn set_custom(&mut self, custom: BTreeMap<String, Value>) {
        self.custom = custom;
        self.docs.clear();
        self.reload();
    }

    pub fn set_new_designs(&mut self, enabled: bool) {
        if self.new_designs == enabled {
            return;
        }
        self.new_designs = enabled;
        self.docs.clear();
        self.reload();
    }

    pub fn set_system_palette(&mut self, colors: Option<TerminalColors>) {
        self.system = colors.filter(|c| c.usable());
        self.docs.remove("system");
        if self.active == "system" {
            self.reload();
        }
    }

    pub fn system_palette(&self) -> Option<&TerminalColors> {
        self.system.as_ref()
    }

    /// All registered names, sorted case-insensitively.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = BUILTIN_V1.iter().map(|(n, _)| n.to_string()).collect();
        names.push(DEFAULT_THEME.into());
        names.push("opencode-classic".into());
        for k in self.custom.keys() {
            if !names.contains(k) {
                names.push(k.clone());
            }
        }
        if !names.iter().any(|n| n == "system") {
            names.push("system".into());
        }
        names.sort_by_key(|a| a.to_lowercase());
        names
    }

    pub fn has(&self, name: &str) -> bool {
        name == "opencode2" || self.names().iter().any(|n| n == name)
    }

    fn source_value(&self, name: &str) -> Option<Value> {
        if name == "system"
            && let Some(colors) = &self.system
        {
            let generated = generate_system(colors, self.mode);
            return if self.new_designs {
                v1::migrate_resolved_new_designs(&generated, &generated).ok()
            } else {
                v1::migrate_resolved(&generated, &generated).ok()
            };
        }
        if let Some(v) = self.custom.get(name) {
            return Some(v.clone());
        }
        if name == "opencode-classic" {
            return serde_json::from_str(OPENCODE_CLASSIC).ok();
        }
        if name == "opencode2" {
            return serde_json::from_str(OPENCODE_V2).ok();
        }
        if name == DEFAULT_THEME || name == "system" {
            return serde_json::from_str(OPENCODE_V2).ok();
        }
        BUILTIN_V1
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, s)| serde_json::from_str(s).ok())
    }

    pub fn document(&mut self, name: &str) -> anyhow::Result<Value> {
        if let Some(d) = self.docs.get(name) {
            return Ok(d.clone());
        }
        let Some(src) = self.source_value(name) else {
            anyhow::bail!("Theme not found: {name}");
        };
        let doc = if name == "system" && self.system.is_some() {
            src
        } else {
            to_document(name, &src, self.new_designs)?
        };
        self.docs.insert(name.to_string(), doc.clone());
        Ok(doc)
    }

    pub fn modes_of(&mut self, name: &str) -> Vec<Mode> {
        self.document(name)
            .map(|d| resolve::modes(&d))
            .unwrap_or_default()
    }

    pub fn supports(&mut self, mode: Mode) -> bool {
        let n = self.active.clone();
        self.modes_of(&n).contains(&mode)
    }

    /// Resolve the active theme; on failure record an error and fall back to `opencode`.
    pub fn reload(&mut self) {
        self.epoch += 1;
        let name = if self.has(&self.active) {
            self.active.clone()
        } else {
            DEFAULT_THEME.to_string()
        };
        match self
            .document(&name)
            .and_then(|d| resolve::resolve_document(&d, self.mode))
        {
            Ok(t) => self.current = t,
            Err(e) => {
                self.errors.push((name.clone(), e.to_string()));
                self.active = DEFAULT_THEME.into();
                let doc: Value = serde_json::from_str(OPENCODE_V2).expect("default theme");
                self.current =
                    resolve::resolve_document(&doc, self.mode).expect("default theme resolves");
            }
        }
    }

    pub fn set(&mut self, name: &str) -> bool {
        if !self.has(name) {
            return false;
        }
        self.active = name.to_string();
        self.reload();
        true
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.docs.remove("system");
        self.reload();
    }

    /// Effective mode of the active theme.
    pub fn effective_mode(&self) -> Mode {
        self.current.mode.unwrap_or(self.mode)
    }

    pub fn theme(&self) -> &Theme {
        &self.current
    }
}

#[cfg(test)]
mod tests;

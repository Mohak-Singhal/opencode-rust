//! TUI-local persistent state, file-compatible with upstream (spec §7.3):
//! `<state>/model.json`, `session.json`, `prompt-history.jsonl`, `prompt-stash.jsonl`,
//! `frecency.jsonl`, and the keyed store `<state>/<channel>/tui/<key>.json`.

mod history;
mod models;
mod prompt;
#[cfg(test)]
mod tests;

pub use history::{History, Stash, StashEntry};
pub use models::{ModelKey, ModelPrefs, cycle_model_speed, cycle_variant};
pub use prompt::{PastedSource, PastedText, PromptInfo, expand_pasted_text_placeholders};

use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const MAX_HISTORY: usize = 50;
pub const MAX_STASH: usize = 50;
pub const MAX_FRECENCY: usize = 1000;

fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .split('\n')
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn write_lines<T: Serialize>(path: &Path, items: &[T]) {
    let mut text = String::new();
    for i in items {
        text.push_str(&serde_json::to_string(i).unwrap_or_default());
        text.push('\n');
    }
    // Rewrites (history truncation and stash removal) must never leave a partially-written JSONL file.
    let _ = crate::util::paths::write_atomic(path, text.as_bytes());
}

fn append_line<T: Serialize>(path: &Path, item: &T) {
    use std::io::Write;
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let Ok(mut line) = serde_json::to_vec(item) else {
        return;
    };
    line.push(b'\n');
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        // One append write keeps each serialized JSONL entry together with other local writers.
        let _ = f.write_all(&line);
    }
}

/// `session.json` `{pinned: string[]}`.
#[derive(Clone, Debug, Default)]
pub struct SessionPins {
    pub path: Option<PathBuf>,
    pub pinned: Vec<String>,
}

impl SessionPins {
    pub fn load(path: PathBuf) -> SessionPins {
        let pinned = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| {
                v.get("pinned").and_then(|p| p.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
            })
            .unwrap_or_default();
        SessionPins {
            path: Some(path),
            pinned,
        }
    }
    pub fn toggle(&mut self, id: &str) {
        if let Some(i) = self.pinned.iter().position(|p| p == id) {
            self.pinned.remove(i);
        } else {
            self.pinned.push(id.into());
        }
        if let Some(p) = &self.path {
            let _ = crate::util::paths::write_atomic(
                p,
                serde_json::to_string_pretty(&json!({ "pinned": self.pinned }))
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }
    }
}

/// Keyed JSON store at `<state>/<channel>/tui/<key>.json`.
#[derive(Clone, Debug)]
pub struct KeyedStore {
    pub dir: PathBuf,
}

impl KeyedStore {
    pub fn new(state: &Path, channel: &str) -> KeyedStore {
        KeyedStore {
            dir: state.join(channel).join("tui"),
        }
    }
    fn valid(key: &str) -> bool {
        regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]*$")
            .expect("constant regex")
            .is_match(key)
    }
    pub fn get(&self, key: &str) -> Option<Value> {
        if !Self::valid(key) {
            return None;
        }
        std::fs::read_to_string(self.dir.join(format!("{key}.json")))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
    }
    pub fn update(&self, key: &str, f: impl FnOnce(&mut Value)) {
        if !Self::valid(key) {
            return;
        }
        let mut v = self.get(key).unwrap_or(json!({}));
        f(&mut v);
        let _ = crate::util::paths::write_atomic(
            &self.dir.join(format!("{key}.json")),
            serde_json::to_string(&v).unwrap_or_default().as_bytes(),
        );
    }
}

/// `frecency.jsonl`: `{path, frequency, lastOpen}` lines, ≤1000.
pub fn frecency_touch(path: &Path, file: &str) {
    let mut entries = read_lines(path);
    let now = crate::util::locale::now_ms();
    let mut found = false;
    for e in entries.iter_mut() {
        if e.get("path").and_then(|p| p.as_str()) == Some(file) {
            let f = e.get("frequency").and_then(|f| f.as_f64()).unwrap_or(0.0) + 1.0;
            e["frequency"] = json!(f);
            e["lastOpen"] = json!(now);
            found = true;
        }
    }
    if !found {
        entries.push(json!({ "path": file, "frequency": 1, "lastOpen": now }));
    }
    if entries.len() > MAX_FRECENCY {
        entries = entries.split_off(entries.len() - MAX_FRECENCY);
    }
    write_lines(path, &entries);
}

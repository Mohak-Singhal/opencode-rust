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

/// Prompt history (`prompt-history.jsonl`) and this prompt's place in it. 2.3.0 (#63262): browsing keeps the
/// live draft, so Down past the newest entry brings it back.
#[derive(Clone, Debug, Default)]
pub struct History {
    pub path: Option<PathBuf>,
    pub entries: Vec<PromptInfo>,
    pub index: isize,
    /// The prompt as it was when browsing started (text, mode, pastes, files).
    pub draft: Option<PromptInfo>,
}

impl History {
    pub fn load(path: PathBuf) -> History {
        let mut entries: Vec<PromptInfo> = read_lines(&path)
            .iter()
            .filter_map(PromptInfo::parse)
            .collect();
        if entries.len() > MAX_HISTORY {
            entries = entries.split_off(entries.len() - MAX_HISTORY);
        }
        if !entries.is_empty() {
            write_lines(&path, &entries);
        }
        History {
            path: Some(path),
            entries,
            index: 0,
            draft: None,
        }
    }

    /// Leave the history: the prompt was replaced or cleared.
    pub fn reset(&mut self) {
        self.index = 0;
        self.draft = None;
    }

    /// `move(direction, input)`; `None` when navigation is refused. `current` is the live prompt, saved as the
    /// draft when browsing starts.
    pub fn step(
        &mut self,
        direction: isize,
        input: &str,
        current: impl FnOnce() -> PromptInfo,
    ) -> Option<PromptInfo> {
        let len = self.entries.len() as isize;
        let at = |i: isize| -> Option<&PromptInfo> {
            let idx = if i >= 0 { i } else { len + i };
            if idx < 0 || idx >= len {
                None
            } else {
                self.entries.get(idx as usize)
            }
        };
        let next = self.index + direction;
        if next < -len || next > 0 {
            return None;
        }
        // An edited entry stays put.
        if self.index < 0
            && !input.is_empty()
            && at(self.index).map(|e| e.text.as_str()) != Some(input)
        {
            return None;
        }
        if self.index == 0 {
            self.draft = Some(PromptInfo {
                text: input.to_string(),
                ..current()
            });
        }
        self.index = next;
        if next != 0 {
            let mut entry = at(next).cloned()?;
            // `{ ...emptyPrompt(), ...entry }`.
            entry.skills.get_or_insert_default();
            return Some(entry);
        }
        self.draft.take()
    }

    pub fn append(&mut self, entry: PromptInfo) {
        self.reset();
        if self.entries.last() == Some(&entry) {
            return;
        }
        self.entries.push(entry.clone());
        if self.entries.len() > MAX_HISTORY {
            self.entries = self.entries.split_off(self.entries.len() - MAX_HISTORY);
            if let Some(p) = &self.path {
                write_lines(p, &self.entries);
            }
            return;
        }
        if let Some(p) = &self.path {
            append_line(p, &entry);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StashEntry {
    pub prompt: PromptInfo,
    pub timestamp: i64,
}

/// Prompt stash (`prompt-stash.jsonl`).
#[derive(Clone, Debug, Default)]
pub struct Stash {
    pub path: Option<PathBuf>,
    pub entries: Vec<StashEntry>,
}

impl Stash {
    pub fn load(path: PathBuf) -> Stash {
        let mut entries: Vec<StashEntry> = read_lines(&path)
            .into_iter()
            .filter_map(|v| {
                let prompt = PromptInfo::parse(v.get("prompt")?)?;
                let timestamp = v.get("timestamp")?.as_f64()? as i64;
                Some(StashEntry { prompt, timestamp })
            })
            .collect();
        if entries.len() > MAX_STASH {
            entries = entries.split_off(entries.len() - MAX_STASH);
        }
        if !entries.is_empty() {
            write_lines(&path, &entries);
        }
        Stash {
            path: Some(path),
            entries,
        }
    }
    pub fn push(&mut self, prompt: PromptInfo) {
        let e = StashEntry {
            prompt,
            timestamp: crate::util::locale::now_ms(),
        };
        self.entries.push(e.clone());
        if self.entries.len() > MAX_STASH {
            self.entries = self.entries.split_off(self.entries.len() - MAX_STASH);
            self.save();
            return;
        }
        if let Some(p) = &self.path {
            append_line(p, &e);
        }
    }
    pub fn pop(&mut self) -> Option<PromptInfo> {
        let e = self.entries.pop()?;
        self.save();
        Some(e.prompt)
    }
    pub fn remove(&mut self, index: usize) -> Option<StashEntry> {
        if index >= self.entries.len() {
            return None;
        }
        let e = self.entries.remove(index);
        self.save();
        Some(e)
    }
    fn save(&self) {
        if let Some(p) = &self.path {
            write_lines(p, &self.entries);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelKey {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
}

/// `model.json` (`src/model-preference.ts`): recent (≤10 MRU), favorite, variant, speed; unknown keys kept.
#[derive(Clone, Debug, Default)]
pub struct ModelPrefs {
    pub path: Option<PathBuf>,
    pub recent: Vec<ModelKey>,
    pub favorite: Vec<ModelKey>,
    pub variant: Map<String, Value>,
    pub speed: Map<String, Value>,
}

fn models_of(v: Option<&Value>) -> Vec<ModelKey> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|i| {
                    let p = i.get("providerID")?.as_str().filter(|s| !s.is_empty())?;
                    let m = i.get("modelID")?.as_str().filter(|s| !s.is_empty())?;
                    Some(ModelKey {
                        provider_id: p.into(),
                        model_id: m.into(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

impl ModelPrefs {
    pub fn load(path: PathBuf) -> ModelPrefs {
        let v: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        let variant = v
            .get("variant")
            .and_then(|x| x.as_object())
            .map(|o| {
                o.iter()
                    .filter(|(k, v)| !k.is_empty() && v.as_str().is_some_and(|s| !s.is_empty()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let speed = v
            .get("speed")
            .and_then(|x| x.as_object())
            .map(|o| {
                o.iter()
                    .filter(|(k, v)| !k.is_empty() && v.as_str().is_some_and(|s| !s.is_empty()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        ModelPrefs {
            recent: models_of(v.get("recent")),
            favorite: models_of(v.get("favorite")),
            variant,
            speed,
            path: Some(path),
        }
    }

    fn update(&self, patch: Value) {
        let Some(path) = &self.path else { return };
        let mut current: Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        if !current.is_object() {
            current = json!({});
        }
        for (k, v) in patch.as_object().unwrap() {
            current[k] = v.clone();
        }
        let _ = crate::util::paths::write_atomic(
            path,
            serde_json::to_string_pretty(&current)
                .unwrap_or_default()
                .as_bytes(),
        );
    }

    pub fn add_recent(&mut self, provider: &str, model: &str) {
        let key = ModelKey {
            provider_id: provider.into(),
            model_id: model.into(),
        };
        let mut next = vec![key.clone()];
        for r in &self.recent {
            if next.len() >= 10 {
                break;
            }
            if !next.contains(r) {
                next.push(r.clone());
            }
        }
        self.recent = next;
        self.update(json!({ "recent": self.recent }));
    }

    pub fn set_favorite(&mut self, provider: &str, model: &str, enabled: bool) {
        let key = ModelKey {
            provider_id: provider.into(),
            model_id: model.into(),
        };
        self.favorite.retain(|k| *k != key);
        if enabled {
            self.favorite.insert(0, key);
        }
        self.update(json!({ "favorite": self.favorite }));
    }

    pub fn is_favorite(&self, provider: &str, model: &str) -> bool {
        self.favorite
            .iter()
            .any(|k| k.provider_id == provider && k.model_id == model)
    }

    pub fn set_variant(&mut self, key: &str, variant: Option<&str>) {
        match variant {
            Some(v) => {
                self.variant.insert(key.into(), Value::String(v.into()));
            }
            None => {
                self.variant.remove(key);
            }
        }
        self.update(json!({ "variant": self.variant }));
    }

    pub fn variant(&self, key: &str) -> Option<String> {
        self.variant
            .get(key)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    }

    pub fn set_speed(&mut self, key: &str, speed: Option<&str>) {
        match speed {
            Some(speed) => {
                self.speed.insert(key.into(), Value::String(speed.into()));
            }
            None => {
                self.speed.remove(key);
            }
        }
        self.update(json!({ "speed": self.speed }));
    }

    pub fn speed(&self, key: &str) -> Option<String> {
        self.speed
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }
}

/// Slower speeds, standard, then faster speeds; wraps around like `cycleModelSpeed`.
pub fn cycle_model_speed(
    current: Option<&str>,
    speeds: &[crate::api::types::ModelSpeed],
) -> Option<String> {
    if speeds.is_empty() {
        return None;
    }
    let mut order: Vec<&str> = speeds
        .iter()
        .filter(|speed| !speed.faster)
        .map(|speed| speed.id.as_str())
        .collect();
    order.push("standard");
    order.extend(
        speeds
            .iter()
            .filter(|speed| speed.faster)
            .map(|speed| speed.id.as_str()),
    );
    let index = order
        .iter()
        .position(|item| *item == current.unwrap_or("standard"))
        .unwrap_or(order.len() - 1);
    Some(order[(index + 1) % order.len()].to_string())
}

/// `cycleModelVariant`.
pub fn cycle_variant(current: Option<&str>, variants: &[String]) -> Option<String> {
    let named: Vec<&String> = variants.iter().filter(|v| *v != "default").collect();
    if named.is_empty() {
        return None;
    }
    let value = current.filter(|c| *c != "default");
    match value {
        None => Some(named[0].clone()),
        Some(v) => match named.iter().position(|n| *n == v) {
            Some(i) if i + 1 < named.len() => Some(named[i + 1].clone()),
            _ => None,
        },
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
            .unwrap()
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

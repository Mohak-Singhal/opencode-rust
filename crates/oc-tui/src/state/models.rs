//! Model preferences (`model.json`): recent and favorite models, per-model variant and speed, and their cycling.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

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
        for (k, v) in patch.as_object().into_iter().flatten() {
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

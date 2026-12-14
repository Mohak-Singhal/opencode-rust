//! TUI keybind configuration (`packages/tui/src/config/keybind.ts`).
//!
//! The `Definitions` table (name, default binding, description) is ported verbatim and in
//! source order. Decoding reproduces the Effect Schema `KeybindOverrides` struct: known keys
//! are validated against `BindingValue`, unknown keys are stripped, and the decoded object is
//! keyed in definition order (Effect emits struct properties in schema order).

mod binding;
mod definitions;
#[cfg(test)]
mod tests;

pub use binding::{
    decode_binding_item, decode_binding_object, decode_binding_value, decode_key_stroke,
};
pub use definitions::DEFINITIONS;

use indexmap::IndexMap;
use serde_json::Value;

/// `LeaderDefault`.
pub const LEADER_DEFAULT: &str = "ctrl+x";

/// A definition's default binding value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultBinding {
    /// A comma-separated binding string (or `"none"`).
    Str(&'static str),
    /// A structured binding, stored as JSON text.
    Json(&'static str),
}

impl DefaultBinding {
    pub fn to_value(&self) -> Value {
        match self {
            DefaultBinding::Str(s) => Value::String((*s).to_string()),
            DefaultBinding::Json(text) => {
                serde_json::from_str(text).expect("valid default binding JSON")
            }
        }
    }
}

/// One keybind definition (`keybind(value, description)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Definition {
    pub name: &'static str,
    pub default: DefaultBinding,
    pub description: &'static str,
}

/// `name in Definitions`.
pub fn is_definition(name: &str) -> bool {
    definition(name).is_some()
}

/// Look up a definition by its dotted command name.
pub fn definition(name: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|d| d.name == name)
}

/// `TuiKeybind.defaultValue(name)`.
pub fn default_value(name: &str) -> Option<Value> {
    definition(name).map(|d| d.default.to_value())
}

/// `TuiKeybind.Descriptions[name]`.
pub fn description(name: &str) -> Option<&'static str> {
    definition(name).map(|d| d.description)
}

/// `TuiKeybind.unknownKeys(input)`: keys that are not definition names, in input order.
pub fn unknown_keys<'a>(input: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    unknown_keys_in(DEFINITIONS, input)
}

pub(crate) fn unknown_keys_in<'a>(
    defs: &[Definition],
    input: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    input
        .into_iter()
        .filter(|k| !defs.iter().any(|d| d.name == k.as_str()))
        .cloned()
        .collect()
}

/// Decode `KeybindOverrides` (Effect `Schema.Struct` of optional `BindingValue`s).
///
/// Returns `None` when the input is not a plain object or any known key holds an invalid
/// binding. Unknown keys are stripped; the result is keyed in definition order.
pub fn decode_overrides(input: &Value) -> Option<IndexMap<String, Value>> {
    decode_overrides_in(DEFINITIONS, input)
}

pub(crate) fn decode_overrides_in(
    defs: &[Definition],
    input: &Value,
) -> Option<IndexMap<String, Value>> {
    let object = input.as_object()?;
    let mut out = IndexMap::new();
    for def in defs {
        if let Some(value) = object.get(def.name) {
            out.insert(def.name.to_string(), decode_binding_value(value)?);
        }
    }
    Some(out)
}

/// `TuiKeybind.parse(keybinds)`: rejects unknown names with the verbatim upstream message, then
/// resolves every definition to its override (`?? default`) decoded as a `BindingValue`.
///
/// Errors: `Unrecognized keybind: a` / `Unrecognized keybinds: a, b`. An override that does not
/// decode as a `BindingValue` yields `Invalid keybind: <name>` (upstream throws Effect's decode
/// error there; overrides that went through [`decode_overrides`] never hit this).
pub fn parse(keybinds: &IndexMap<String, Value>) -> Result<IndexMap<String, Value>, String> {
    parse_in(DEFINITIONS, keybinds)
}

pub(crate) fn parse_in(
    defs: &[Definition],
    keybinds: &IndexMap<String, Value>,
) -> Result<IndexMap<String, Value>, String> {
    let invalid = unknown_keys_in(defs, keybinds.keys());
    if !invalid.is_empty() {
        return Err(format!(
            "Unrecognized keybind{}: {}",
            if invalid.len() == 1 { "" } else { "s" },
            invalid.join(", ")
        ));
    }
    let mut out = IndexMap::new();
    for def in defs {
        let value = match keybinds.get(def.name) {
            Some(v) if !v.is_null() => v.clone(),
            _ => def.default.to_value(),
        };
        let decoded =
            decode_binding_value(&value).ok_or_else(|| format!("Invalid keybind: {}", def.name))?;
        out.insert(def.name.to_string(), decoded);
    }
    Ok(out)
}

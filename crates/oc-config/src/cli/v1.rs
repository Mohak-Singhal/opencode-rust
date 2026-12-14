//! Legacy v1 TUI configuration (`packages/tui/src/config/v1/index.tsx`, `v1/keybind.ts`).
//!
//! Used by the `cli.json` migration: `COMMAND_MAP` renames v1 snake_case keybind names to v2
//! dotted command names, and [`decode_tui_v1`] reproduces the whole-object Effect Schema decode
//! of `TuiConfigV1.Info` (excess properties ignored; any invalid declared field rejects the
//! whole document).

mod command_table;
mod decode;
mod definitions;
#[cfg(test)]
mod tests;

pub use command_table::{COMMAND_MAP, command_map, is_legacy_target, legacy_targets};
pub use decode::{decode_cursor, decode_sounds, decode_tui_v1};
pub use definitions::V1_DEFINITIONS;

use indexmap::IndexMap;
use serde_json::{Map, Number, Value};

/// Decode v1 `KeybindOverrides` (v1 definition names; unknown keys stripped).
pub fn decode_v1_overrides(input: &Value) -> Option<IndexMap<String, Value>> {
    super::keybind::decode_overrides_in(V1_DEFINITIONS, input)
}

/// v1 `PluginSpec = string | [string, Record<string, unknown>]`.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginSpec {
    Name(String),
    Tuple(String, Map<String, Value>),
}

/// `ScrollAcceleration = { enabled: boolean }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollAcceleration {
    pub enabled: bool,
}

/// Decoded `TuiConfigV1.Info`. Object-valued fields keep the decoded shape (schema field order).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TuiConfigV1 {
    pub schema: Option<String>,
    pub theme: Option<String>,
    /// v1 keybind overrides keyed by v1 names, in v1 definition order.
    pub keybinds: Option<IndexMap<String, Value>>,
    pub plugin: Option<Vec<PluginSpec>>,
    pub plugin_enabled: Option<IndexMap<String, bool>>,
    /// Positive safe integer.
    pub leader_timeout: Option<Number>,
    /// `{ enabled?, notifications?, sound?, volume? (0..1), sound_pack?, sounds? }`.
    pub attention: Option<IndexMap<String, Value>>,
    /// `{ max_height?: PositiveInt, max_width?: PositiveInt | "auto" }`.
    pub prompt: Option<IndexMap<String, Value>>,
    /// Number >= 0.001.
    pub scroll_speed: Option<Number>,
    pub scroll_acceleration: Option<ScrollAcceleration>,
    /// `"auto" | "stacked"`.
    pub diff_style: Option<String>,
    pub mouse: Option<bool>,
    /// `{ style?: "block"|"underline"|"line"|"default", blinking?: boolean }`.
    pub cursor: Option<Value>,
}

/// `TuiConfigV1.AttentionSoundName` literals (record key order).
pub const ATTENTION_SOUND_NAMES: [&str; 6] = [
    "default",
    "question",
    "permission",
    "error",
    "done",
    "subagent_done",
];

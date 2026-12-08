//! Port of upstream `state/options.ts`.
use super::types::StateArrowHeadStyle;
use crate::merman::core::drawing::BorderStyle;

pub const DEFAULT_STATE_DIAGRAM_MIN_STATE_GAP: i32 = 5;
pub const DEFAULT_STATE_BORDER_STYLE: BorderStyle = BorderStyle::Rounded;
pub const DEFAULT_STATE_ARROW_HEAD_STYLE: StateArrowHeadStyle = StateArrowHeadStyle::Filled;

pub fn normalize_state_min_state_gap(value: Option<i32>) -> i32 {
    value.unwrap_or(DEFAULT_STATE_DIAGRAM_MIN_STATE_GAP).max(1)
}

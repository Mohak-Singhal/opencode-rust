//! Port of upstream `sequence/options.ts`.
use crate::merman::core::drawing::BorderStyle;

pub const DEFAULT_MIN_PARTICIPANT_GAP: i32 = 18;
pub const DEFAULT_FRAGMENT_BORDER_STYLE: BorderStyle = BorderStyle::Rounded;

pub fn normalize_sequence_min_participant_gap(value: Option<i32>) -> i32 {
    value
        .map(|v| v.max(1))
        .unwrap_or(DEFAULT_MIN_PARTICIPANT_GAP)
}

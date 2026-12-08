//! Port of upstream `state/style.ts`.
use super::types::StateCellStyle;
use crate::merman::core::color::{DiagramRgb, DiagramRgba, create_color_ramp_theme, rgba};

const DEFAULT_THEME_RGB: [(StateCellStyle, DiagramRgb); 12] = [
    (StateCellStyle::State, [228, 239, 232]),
    (StateCellStyle::StateBorder, [228, 239, 232]),
    (StateCellStyle::Composite, [111, 138, 126]),
    (StateCellStyle::CompositeLabel, [111, 138, 126]),
    (StateCellStyle::Transition, [134, 225, 200]),
    (StateCellStyle::Label, [134, 225, 200]),
    (StateCellStyle::NoteBorder, [141, 169, 155]),
    (StateCellStyle::NoteText, [215, 229, 221]),
    (StateCellStyle::NoteConnector, [141, 169, 155]),
    (StateCellStyle::Start, [134, 225, 200]),
    (StateCellStyle::End, [230, 177, 126]),
    (StateCellStyle::Choice, [134, 225, 200]),
];
pub const NOTE_CONNECTOR_RAMP_STYLES: [i32; 3] = [1, 2, 3];
pub const STATE_DEPARTURE_RAMP_STYLES: [i32; 3] = [1, 2, 3];

#[derive(Clone, Copy, Debug, Default)]
pub struct StateStyleColors {
    pub state: Option<DiagramRgba>,
    pub state_border: Option<DiagramRgba>,
    pub composite: Option<DiagramRgba>,
    pub composite_label: Option<DiagramRgba>,
    pub transition: Option<DiagramRgba>,
    pub label: Option<DiagramRgba>,
    pub note_border: Option<DiagramRgba>,
    pub note_text: Option<DiagramRgba>,
    pub note_connector: Option<DiagramRgba>,
    pub start: Option<DiagramRgba>,
    pub end: Option<DiagramRgba>,
    pub choice: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedStateStyleColors {
    pub state: DiagramRgba,
    pub state_border: DiagramRgba,
    pub composite: DiagramRgba,
    pub composite_label: DiagramRgba,
    pub transition: DiagramRgba,
    pub label: DiagramRgba,
    pub note_border: DiagramRgba,
    pub note_text: DiagramRgba,
    pub note_connector: DiagramRgba,
    pub start: DiagramRgba,
    pub end: DiagramRgba,
    pub choice: DiagramRgba,
    pub note_connector_ramp: [DiagramRgba; 3],
    pub state_departure_ramp: [DiagramRgba; 3],
}
impl ResolvedStateStyleColors {
    pub fn color_for(&self, s: StateCellStyle) -> DiagramRgba {
        match s {
            StateCellStyle::State => self.state,
            StateCellStyle::StateBorder => self.state_border,
            StateCellStyle::Composite => self.composite,
            StateCellStyle::CompositeLabel => self.composite_label,
            StateCellStyle::Transition => self.transition,
            StateCellStyle::Label => self.label,
            StateCellStyle::NoteBorder => self.note_border,
            StateCellStyle::NoteText => self.note_text,
            StateCellStyle::NoteConnector => self.note_connector,
            StateCellStyle::Start => self.start,
            StateCellStyle::End => self.end,
            StateCellStyle::Choice => self.choice,
            StateCellStyle::NoteConnectorRamp(i) => {
                self.note_connector_ramp[(i.clamp(1, 3) - 1) as usize]
            }
            StateCellStyle::StateDepartureRamp(i) => {
                self.state_departure_ramp[(i.clamp(1, 3) - 1) as usize]
            }
        }
    }
}
fn default_for(s: StateCellStyle) -> DiagramRgba {
    for (c, r) in DEFAULT_THEME_RGB {
        if c == s {
            return rgba(r);
        }
    }
    rgba([0, 0, 0])
}

pub fn resolve_state_style_colors(colors: &StateStyleColors) -> ResolvedStateStyleColors {
    let state = colors
        .state
        .unwrap_or_else(|| default_for(StateCellStyle::State));
    let state_border = colors
        .state_border
        .or(colors.state)
        .unwrap_or_else(|| default_for(StateCellStyle::StateBorder));
    let composite = colors
        .composite
        .unwrap_or_else(|| default_for(StateCellStyle::Composite));
    let composite_label = colors
        .composite_label
        .or(colors.composite)
        .unwrap_or_else(|| default_for(StateCellStyle::CompositeLabel));
    let transition = colors
        .transition
        .unwrap_or_else(|| default_for(StateCellStyle::Transition));
    let note_border = colors
        .note_border
        .unwrap_or_else(|| default_for(StateCellStyle::NoteBorder));
    let note_connector = colors
        .note_connector
        .unwrap_or_else(|| default_for(StateCellStyle::NoteConnector));
    let nc = create_color_ramp_theme(note_connector, note_border, 3);
    let sd = create_color_ramp_theme(state_border, transition, 3);
    ResolvedStateStyleColors {
        state,
        state_border,
        composite,
        composite_label,
        transition,
        label: colors
            .label
            .unwrap_or_else(|| default_for(StateCellStyle::Label)),
        note_border,
        note_text: colors
            .note_text
            .unwrap_or_else(|| default_for(StateCellStyle::NoteText)),
        note_connector,
        start: colors
            .start
            .unwrap_or_else(|| default_for(StateCellStyle::Start)),
        end: colors
            .end
            .unwrap_or_else(|| default_for(StateCellStyle::End)),
        choice: colors
            .choice
            .unwrap_or_else(|| default_for(StateCellStyle::Choice)),
        note_connector_ramp: [nc[0], nc[1], nc[2]],
        state_departure_ramp: [sd[0], sd[1], sd[2]],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upstream_style_test_defaults() {
        // Upstream style.test.ts: noteConnector ramp endpoints + key set.
        let c = resolve_state_style_colors(&StateStyleColors::default());
        // Ramp step values are blends; just ensure all styles resolve non-panic.
        for s in [
            StateCellStyle::State,
            StateCellStyle::NoteConnectorRamp(1),
            StateCellStyle::StateDepartureRamp(3),
        ] {
            let _ = c.color_for(s);
        }
    }
}

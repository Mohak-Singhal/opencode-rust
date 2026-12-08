//! Port of upstream `sequence/style.ts`.
use super::types::SequenceCellStyle;
use crate::merman::core::color::{DiagramRgba, create_color_ramp_theme, rgba};

#[derive(Clone, Copy, Debug, Default)]
pub struct SequenceStyleColors {
    pub participant: Option<DiagramRgba>,
    pub lifeline: Option<DiagramRgba>,
    pub group: Option<DiagramRgba>,
    pub request: Option<DiagramRgba>,
    pub response: Option<DiagramRgba>,
    pub fragment: Option<DiagramRgba>,
    pub fragment_label_bg: Option<DiagramRgba>,
    pub note: Option<DiagramRgba>,
    pub note_bg: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedSequenceStyleColors {
    pub participant: DiagramRgba,
    pub lifeline: DiagramRgba,
    pub group: DiagramRgba,
    pub request: DiagramRgba,
    pub response: DiagramRgba,
    pub fragment: DiagramRgba,
    pub fragment_label_bg: DiagramRgba,
    pub note: DiagramRgba,
    pub note_bg: DiagramRgba,
    pub request_fade: [DiagramRgba; 5],
    pub response_fade: [DiagramRgba; 5],
    pub lifeline_ramp: [DiagramRgba; 3],
}
impl ResolvedSequenceStyleColors {
    pub fn color_for(&self, s: SequenceCellStyle) -> DiagramRgba {
        match s {
            SequenceCellStyle::Participant => self.participant,
            SequenceCellStyle::Lifeline => self.lifeline,
            SequenceCellStyle::Group => self.group,
            SequenceCellStyle::Request => self.request,
            SequenceCellStyle::Response => self.response,
            SequenceCellStyle::Fragment => self.fragment,
            SequenceCellStyle::FragmentLabel => self.fragment,
            SequenceCellStyle::Note | SequenceCellStyle::NoteBadge => self.note,
            SequenceCellStyle::RequestFade(i) => self.request_fade[(i.clamp(1, 5) - 1) as usize],
            SequenceCellStyle::ResponseFade(i) => self.response_fade[(i.clamp(1, 5) - 1) as usize],
            SequenceCellStyle::LifelineRamp(i) => self.lifeline_ramp[(i.clamp(1, 3) - 1) as usize],
        }
    }
    pub fn background_for(&self, s: SequenceCellStyle) -> Option<DiagramRgba> {
        match s {
            SequenceCellStyle::Note | SequenceCellStyle::NoteBadge => Some(self.note_bg),
            SequenceCellStyle::FragmentLabel => Some(self.fragment_label_bg),
            _ => None,
        }
    }
}

pub fn resolve_sequence_style_colors(colors: &SequenceStyleColors) -> ResolvedSequenceStyleColors {
    let participant = colors.participant.unwrap_or_else(|| rgba([228, 239, 232]));
    let lifeline = colors.lifeline.unwrap_or_else(|| rgba([111, 138, 126]));
    let request = colors.request.unwrap_or_else(|| rgba([134, 225, 200]));
    let response = colors.response.unwrap_or_else(|| rgba([230, 177, 126]));
    let rf = create_color_ramp_theme(lifeline, request, 5);
    let sf = create_color_ramp_theme(lifeline, response, 5);
    let lr = create_color_ramp_theme(participant, lifeline, 3);
    ResolvedSequenceStyleColors {
        participant,
        lifeline,
        group: colors.group.unwrap_or_else(|| rgba([76, 99, 89])),
        request,
        response,
        fragment: colors.fragment.unwrap_or_else(|| rgba([154, 184, 169])),
        fragment_label_bg: colors
            .fragment_label_bg
            .unwrap_or_else(|| rgba([28, 43, 36])),
        note: colors.note.unwrap_or_else(|| rgba([215, 229, 221])),
        note_bg: colors.note_bg.unwrap_or_else(|| rgba([36, 56, 47])),
        request_fade: [rf[0], rf[1], rf[2], rf[3], rf[4]],
        response_fade: [sf[0], sf[1], sf[2], sf[3], sf[4]],
        lifeline_ramp: [lr[0], lr[1], lr[2]],
    }
}

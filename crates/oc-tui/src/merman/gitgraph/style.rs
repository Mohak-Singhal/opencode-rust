//! Port of upstream `gitgraph/style.ts`.
use super::types::GitGraphCellStyle;
use crate::merman::core::color::{DiagramRgb, DiagramRgba, rgba};

const BRANCH_RGB: [DiagramRgb; 8] = [
    [134, 225, 200],
    [230, 177, 126],
    [154, 184, 169],
    [198, 160, 246],
    [126, 189, 230],
    [225, 134, 166],
    [190, 210, 120],
    [180, 180, 210],
];

#[derive(Clone, Copy, Debug, Default)]
pub struct GitGraphStyleColors {
    pub primary: Option<DiagramRgba>,
    pub secondary: Option<DiagramRgba>,
    pub muted: Option<DiagramRgba>,
    pub warning: Option<DiagramRgba>,
    pub text: Option<DiagramRgba>,
}

#[derive(Clone, Debug)]
pub struct ResolvedGitGraphStyleColors {
    pub branch: [DiagramRgba; 8],
    pub commit: DiagramRgba,
    pub merge: DiagramRgba,
    pub highlight: DiagramRgba,
    pub reverse: DiagramRgba,
    pub label: DiagramRgba,
}
impl ResolvedGitGraphStyleColors {
    pub fn color_for(&self, s: GitGraphCellStyle) -> DiagramRgba {
        match s {
            GitGraphCellStyle::Branch(i) => self.branch[(i % 8) as usize],
            GitGraphCellStyle::Commit => self.commit,
            GitGraphCellStyle::Merge => self.merge,
            GitGraphCellStyle::Highlight => self.highlight,
            GitGraphCellStyle::Reverse => self.reverse,
            GitGraphCellStyle::Label => self.label,
        }
    }
}

pub fn resolve_gitgraph_style_colors(colors: &GitGraphStyleColors) -> ResolvedGitGraphStyleColors {
    let rail = colors.muted.unwrap_or_else(|| rgba([111, 138, 126]));
    ResolvedGitGraphStyleColors {
        branch: [rail; 8],
        commit: colors.primary.unwrap_or_else(|| rgba(BRANCH_RGB[0])),
        merge: colors.secondary.unwrap_or_else(|| rgba(BRANCH_RGB[2])),
        highlight: colors.warning.unwrap_or_else(|| rgba(BRANCH_RGB[1])),
        reverse: colors.warning.unwrap_or_else(|| rgba(BRANCH_RGB[5])),
        label: colors.text.unwrap_or_else(|| rgba([228, 239, 232])),
    }
}

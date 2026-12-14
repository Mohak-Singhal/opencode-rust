//! Parsing of `skill://<id>[/<file>]` URIs.

/// `SkillDiscovery.isSafeSegment`.
fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
}

/// A parsed `skill://<id>[/<file>]` URI: the skill, the file's path in its memory filesystem, and the canonical URI
/// that permission rules match (so `skill://id/file/` can't slip past a rule for `skill://id/file`).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct SkillUri {
    pub(super) id: String,
    pub(super) target: String,
    pub(super) uri: String,
}

pub(super) fn parse_skill_uri(value: &str) -> Option<SkillUri> {
    let trimmed = value["skill://".len()..].trim_end_matches('/');
    let (id, rest) = trimmed.split_once('/').unwrap_or((trimmed, ""));
    if !safe_segment(id) || (!rest.is_empty() && !rest.split('/').all(safe_segment)) {
        return None;
    }
    Some(SkillUri {
        id: id.to_string(),
        target: format!("/{rest}"),
        uri: if rest.is_empty() {
            format!("skill://{id}")
        } else {
            format!("skill://{id}/{rest}")
        },
    })
}

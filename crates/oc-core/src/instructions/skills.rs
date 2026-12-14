//! The skill listing instruction source.

use serde_json::Value;

use super::{Read, Source, diff_by_key, locale_compare};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: String,
}

fn skill_entries(skills: &[&SkillSummary]) -> Vec<String> {
    skills
        .iter()
        .flat_map(|s| {
            [
                "  <skill>".to_string(),
                format!("    <id>{}</id>", s.id),
                format!("    <name>{}</name>", s.name),
                format!("    <description>{}</description>", s.description),
                "  </skill>".to_string(),
            ]
        })
        .collect()
}

fn render_skills(skills: &[SkillSummary]) -> String {
    let mut lines = vec![
        "Skills provide specialized instructions and workflows for specific tasks.".to_string(),
        "Use the skill tool to load a skill when a task matches its description.".to_string(),
        "The user may also invoke a skill directly. When that happens, its instructions appear in the conversation as a <skill_content> block, the same shape the skill tool returns. A skill that is already present this way does not need to be invoked again.".to_string(),
    ];
    if skills.is_empty() {
        lines.push("No skills are currently available.".into());
    } else {
        lines.push("<available_skills>".into());
        lines.extend(skill_entries(&skills.iter().collect::<Vec<_>>()));
        lines.push("</available_skills>".into());
    }
    lines.join("\n")
}

/// `skills` must already be filtered (not denied, has description, autoinvoke != false).
pub fn skill_source(mut skills: Vec<SkillSummary>) -> Source {
    skills.sort_by(|a, b| locale_compare(&a.id, &b.id));
    let read = if skills.is_empty() {
        Read::Removed
    } else {
        Read::Value(
            serde_json::to_value(&skills)
                .expect("serializing a plain derived type to JSON cannot fail"),
        )
    };
    let decode = |v: &Value| serde_json::from_value::<Vec<SkillSummary>>(v.clone()).ok();
    Source {
        key: "core/skill-guidance".into(),
        read,
        initial: Box::new(move |v| decode(v).map(|s| render_skills(&s))),
        changed: Box::new(move |p, c| {
            let current = decode(c)?;
            let Some(previous) = decode(p) else {
                return Some(render_skills(&current));
            };
            let (added, removed, changed) = diff_by_key(
                &previous,
                &current,
                |s| s.id.clone(),
                |a, b| a.name != b.name || a.description != b.description,
            );
            // Added, changed, and removed skills render as deltas; the full list is restated only when no entry differs.
            if added.is_empty() && changed.is_empty() && removed.is_empty() {
                return Some(format!(
                    "The available skills have changed. This list supersedes the previous available skills list.\n{}",
                    render_skills(&current)
                ));
            }
            let mut lines = Vec::new();
            if !added.is_empty() {
                lines.push(
                    "New skills are available in addition to those previously listed:".to_string(),
                );
                lines.extend(skill_entries(&added));
            }
            if !changed.is_empty() {
                lines.push(
                    "The following skills have changed. Each entry replaces the previously listed skill with the same ID:"
                        .to_string(),
                );
                lines.extend(skill_entries(
                    &changed.iter().map(|(_, c)| *c).collect::<Vec<_>>(),
                ));
            }
            if !removed.is_empty() {
                lines.push(format!(
                    "The following skill IDs are no longer available and must not be used: {}.",
                    removed
                        .iter()
                        .map(|s| s.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            Some(lines.join("\n"))
        }),
        removed: Box::new(|_| {
            Some(
                "Skill guidance is no longer available. Do not use any previously listed skill."
                    .into(),
            )
        }),
    }
}

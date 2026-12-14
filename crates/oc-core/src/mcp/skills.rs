//! MCP Skills (`core/plugin/mcp-skill.ts`): IDs, manifests and lazy file metadata.

use std::collections::HashMap;
use std::path::PathBuf;

use indexmap::IndexMap;

use oc_config::sources::Skill;
use oc_mcp::skills::{McpSkill, SkillResources};

fn uri_segments_any(uri: &str) -> Vec<String> {
    let without_scheme = uri.split_once("://").map(|(_, rest)| rest).unwrap_or(uri);
    without_scheme
        .strip_suffix("/SKILL.md")
        .unwrap_or(without_scheme)
        .split('/')
        .map(str::to_string)
        .collect()
}

/// The canonical listed MCP skill ID. Duplicate names on one server receive the shortest unique URI suffix.
pub fn ids(skills: &[McpSkill]) -> Vec<(String, McpSkill)> {
    let mut groups: IndexMap<String, Vec<McpSkill>> = IndexMap::new();
    for skill in skills {
        if matches!(&skill.entry.resources, SkillResources::Manifest(_)) {
            let name = skill
                .entry
                .frontmatter
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            groups
                .entry(format!("{}:{name}", skill.server))
                .or_default()
                .push(skill.clone());
        }
    }
    let mut out = Vec::new();
    for (base, group) in groups {
        if group.len() == 1 {
            out.push((base, group[0].clone()));
            continue;
        }
        let segments: Vec<Vec<String>> = group
            .iter()
            .map(|s| uri_segments_any(&s.entry.uri))
            .collect();
        let longest = segments.iter().map(Vec::len).max().unwrap_or(1);
        let labels = (2..=longest)
            .map(|n| {
                segments
                    .iter()
                    .map(|parts| {
                        parts
                            .iter()
                            .rev()
                            .take(n)
                            .rev()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(".")
                    })
                    .collect::<Vec<_>>()
            })
            .find(|labels| {
                labels
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == labels.len()
            });
        let labels = labels.unwrap_or_else(|| {
            group
                .iter()
                .zip(&segments)
                .map(|(skill, parts)| {
                    let path = parts.join(".");
                    format!(
                        "{path}.{}",
                        &oc_util::hash::sha256(skill.entry.uri.as_bytes())[..8]
                    )
                })
                .collect()
        });
        let server = group[0].server.clone();
        out.extend(
            group
                .into_iter()
                .zip(labels)
                .map(|(skill, label)| (format!("{server}:{label}"), skill)),
        );
    }
    out
}

/// Registers manifest-backed skills without reading their bodies or resource files.
pub fn register(skills: &[McpSkill]) -> (Vec<Skill>, HashMap<String, McpSkill>) {
    let mut registered = Vec::new();
    let mut by_id = HashMap::new();
    for (id, skill) in ids(skills) {
        if !crate::skills::discovery::is_safe_segment(&id) {
            continue;
        }
        let SkillResources::Manifest(resources) = &skill.entry.resources else {
            continue;
        };
        let root = skill
            .entry
            .uri
            .rsplit_once('/')
            .map(|(root, _)| format!("{root}/"))
            .unwrap_or_default();
        let mut files = Vec::new();
        for resource in resources {
            let Some(file) = resource.uri.strip_prefix(&root) else {
                continue;
            };
            if file == "SKILL.md" || !crate::skills::discovery::is_safe_relative_path(file) {
                continue;
            }
            files.push((file.to_string(), String::new()));
        }
        files.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        let description = skill
            .entry
            .frontmatter
            .get("description")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        registered.push(Skill {
            id: id.clone(),
            name: id.clone(),
            description,
            autoinvoke: None,
            path: PathBuf::from(format!("skill://{id}/SKILL.md")),
            content: String::new(),
            files,
        });
        by_id.insert(id, skill);
    }
    (registered, by_id)
}

/// A direct skill resolver address: `<server>:<scheme>://.../SKILL.md`.
pub fn address(value: &str) -> Option<(String, String)> {
    let (server, uri) = value.split_once(':')?;
    if server.is_empty() || !uri.ends_with("/SKILL.md") || uri.split_once("://").is_none() {
        return None;
    }
    Some((server.to_string(), uri.to_string()))
}

/// A direct URI's stable ID, matching the upstream resolver's whole path joined by dots.
pub fn confirmed_id(server: &str, uri: &str) -> Option<String> {
    let parts = uri_segments_any(uri);
    if parts.is_empty()
        || parts
            .iter()
            .any(|part| !crate::skills::discovery::is_safe_segment(part))
    {
        return None;
    }
    Some(format!("{server}:{}", parts.join(".")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn skill(uri: &str, name: &str) -> McpSkill {
        McpSkill {
            server: "team".into(),
            entry: oc_mcp::skills::SkillEntry {
                uri: uri.into(),
                frontmatter: json!({"name":name,"description":"A skill"})
                    .as_object()
                    .unwrap()
                    .clone(),
                resources: SkillResources::Manifest(vec![
                    oc_mcp::skills::SkillResource {
                        uri: uri.into(),
                        size: 0,
                        digest: format!("sha256:{}", "0".repeat(64)),
                    },
                    oc_mcp::skills::SkillResource {
                        uri: uri.replace("SKILL.md", "references/guide.md"),
                        size: 0,
                        digest: format!("sha256:{}", "0".repeat(64)),
                    },
                ]),
                raw: json!({}).as_object().unwrap().clone(),
            },
        }
    }

    #[test]
    fn duplicate_skill_names_use_shortest_unique_uri_suffix() {
        let entries = vec![
            skill("skill://acme/billing/refunds/SKILL.md", "refunds"),
            skill("skill://acme/support/refunds/SKILL.md", "refunds"),
        ];
        let ids = ids(&entries)
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        assert_eq!(ids, ["team:billing.refunds", "team:support.refunds"]);
    }

    #[test]
    fn registers_manifest_metadata_without_loading_bodies() {
        let (skills, map) = register(&[skill("skill://acme/billing/SKILL.md", "billing")]);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "team:billing");
        assert_eq!(skills[0].content, "");
        assert_eq!(
            skills[0].path,
            PathBuf::from("skill://team:billing/SKILL.md")
        );
        assert_eq!(
            skills[0].files,
            [("references/guide.md".into(), String::new())]
        );
        assert!(map.contains_key("team:billing"));
    }

    #[test]
    fn explicit_uri_resolution_uses_server_and_dot_separated_path() {
        assert_eq!(
            address("docs:skill://acme/billing/refunds/SKILL.md"),
            Some((
                "docs".into(),
                "skill://acme/billing/refunds/SKILL.md".into()
            ))
        );
        assert_eq!(
            confirmed_id("docs", "skill://acme/billing/refunds/SKILL.md").as_deref(),
            Some("docs:acme.billing.refunds")
        );
        assert!(address("docs:skill://acme/../secret/SKILL.md").is_some());
        assert_eq!(
            confirmed_id("docs", "skill://acme/../secret/SKILL.md"),
            None
        );
        assert_eq!(address("docs:skill://acme/nope.md"), None);
    }
}

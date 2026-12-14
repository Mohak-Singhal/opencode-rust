//! Skill and instruction loading for tools, including MCP-backed skills.

use super::CoreHost;
use oc_tools::host::*;
use serde_json::Value;
use std::path::PathBuf;

fn skill_info(id: &str, remote: &oc_mcp::skills::McpSkill) -> Result<SkillInfo, String> {
    let (mut registered, _) = crate::mcp::skills::register(std::slice::from_ref(remote));
    let mut skill = registered
        .pop()
        .ok_or_else(|| format!("MCP skill {id} is not manifest-backed"))?;
    skill.id = id.to_string();
    skill.name = id.to_string();
    skill.path = PathBuf::from(format!("skill://{id}/SKILL.md"));
    Ok(SkillInfo {
        id: skill.id,
        name: skill.name,
        description: skill.description,
        path: skill.path,
        content: skill.content,
        files: skill.files,
    })
}

impl CoreHost {
    pub(super) async fn load_instructions(
        &self,
        session_id: &str,
        paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        let session = self
            .app
            .sessions
            .get(session_id)
            .map_err(|e| e.to_string())?;
        // Dedupe against paths already loaded into current history.
        let loaded: Vec<String> = self
            .app
            .db
            .session_messages(session_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|(_, m)| match m {
                oc_schema::Message::Synthetic {
                    metadata: Some(meta),
                    ..
                } => meta
                    .get("instruction")
                    .and_then(|i| i.get("paths"))
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| p.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    }),
                _ => None,
            })
            .flatten()
            .collect();
        let files: Vec<crate::instructions::File> = paths
            .into_iter()
            .map(|p| p.display().to_string())
            .filter(|p| !loaded.contains(p))
            .filter_map(|p| {
                std::fs::read_to_string(&p)
                    .ok()
                    .map(|content| crate::instructions::File { path: p, content })
            })
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let project = crate::project::get(&self.app.bus, &session.project_id)
            .ok()
            .flatten()
            .and_then(|p| {
                p.get("canonical")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| PathBuf::from(&session.location.directory));
        let (text, description, metadata) = crate::discovery::nested_synthetic(&files, &project);
        self.app
            .bus
            .commit_one(oc_schema::event::SessionEvent::Synthetic {
                session_id: session_id.into(),
                text,
                description: Some(description),
                metadata: metadata.as_object().cloned(),
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) async fn get_skill(&self, id: &str) -> Result<Option<SkillInfo>, String> {
        if let Some(skill) = self.skills.iter().find(|s| s.id == id).cloned() {
            return Ok(Some(skill));
        }
        let Some((server, uri)) = crate::mcp::skills::address(id) else {
            return Ok(None);
        };
        let Some(mcp) = &self.mcp else {
            return Ok(None);
        };
        let remote = mcp
            .get_skill(&server, &uri)
            .await
            .map_err(|error| format!("MCP server \"{server}\" did not confirm {uri}: {error}"))?;
        let Some(remote) = remote else {
            return Ok(None);
        };
        if matches!(
            &remote.entry.resources,
            oc_mcp::skills::SkillResources::Dynamic
        ) {
            return Ok(None);
        }
        let Some(resolved_id) = crate::mcp::skills::confirmed_id(&server, &uri) else {
            return Ok(None);
        };
        let remote = self
            .mcp_skill_entries
            .read()
            .get(&resolved_id)
            .cloned()
            .unwrap_or(remote);
        let skill = skill_info(&resolved_id, &remote)?;
        self.mcp_skill_entries
            .write()
            .entry(resolved_id)
            .or_insert(remote);
        Ok(Some(skill))
    }

    pub(super) async fn load_skill_content(&self, id: &str) -> Result<Option<String>, String> {
        let Some(remote) = self.mcp_skill_entries.read().get(id).cloned() else {
            return Ok(self
                .skills
                .iter()
                .find(|skill| skill.id == id)
                .map(|skill| skill.content.clone()));
        };
        let Some(mcp) = &self.mcp else {
            return Err("MCP is unavailable".into());
        };
        let result = mcp
            .read_skill(&remote.server, &remote.entry, None)
            .await
            .map_err(|error| format!("Failed to load SKILL.md of MCP skill {id}: {error}"))?;
        let body = result
            .body
            .ok_or_else(|| format!("MCP skill {id} did not return a verified SKILL.md body"))?;
        Ok(Some(format!(
            "This skill comes from MCP server \"{}\", not from this machine.\n\n{body}",
            remote.server
        )))
    }

    pub(super) async fn list_skills(&self) -> Result<Vec<SkillInfo>, String> {
        Ok(self.skills.as_ref().clone())
    }

    pub(super) async fn read_skill_file(
        &self,
        id: &str,
        file: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        if file.is_empty() {
            return Ok(None);
        }
        let remote = self.mcp_skill_entries.read().get(id).cloned();
        let Some(remote) = remote else {
            return Ok(self
                .skills
                .iter()
                .find(|skill| skill.id == id)
                .and_then(|skill| {
                    if file == "SKILL.md" {
                        Some(skill.content.as_bytes().to_vec())
                    } else {
                        skill
                            .files
                            .iter()
                            .find(|(path, _)| path == file)
                            .map(|(_, text)| text.as_bytes().to_vec())
                    }
                }));
        };
        if file == "SKILL.md" {
            let Some(mcp) = &self.mcp else {
                return Err("MCP is unavailable".into());
            };
            let result = mcp
                .read_skill(&remote.server, &remote.entry, None)
                .await
                .map_err(|error| format!("Failed to load SKILL.md of MCP skill {id}: {error}"))?;
            return result
                .body
                .map(|body| Some(body.into_bytes()))
                .ok_or_else(|| format!("MCP skill {id} did not return a verified SKILL.md body"));
        }
        if remote.entry.resource(Some(file)).is_none() {
            return Ok(None);
        }
        let Some(mcp) = &self.mcp else {
            return Err("MCP is unavailable".into());
        };
        let result = mcp
            .read_skill(&remote.server, &remote.entry, Some(file))
            .await
            .map_err(|error| format!("Failed to load {file} of MCP skill {id}: {error}"))?;
        Ok(Some(result.bytes))
    }
}

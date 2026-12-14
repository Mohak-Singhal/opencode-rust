//! Listing tools, prompts, resources and skills.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::error::McpError;
use crate::protocol::ElicitationHandler;

use super::Connection;

impl Connection {
    pub async fn tools(&self) -> Result<Vec<Map<String, Value>>, McpError> {
        let options = self.catalog_options();
        let items = self
            .list("list MCP tools", || self.client.list_tools(&options))
            .await?;
        Ok(crate::tool_check::check_tools(&self.server, items))
    }

    pub async fn prompts(&self) -> Result<Vec<Map<String, Value>>, McpError> {
        let options = self.catalog_options();
        let items = self
            .list("list MCP prompts", || self.client.list_prompts(&options))
            .await?;
        Ok(items
            .into_iter()
            .filter_map(|v| v.as_object().cloned())
            .collect())
    }

    pub async fn resources(&self) -> Result<Vec<Map<String, Value>>, McpError> {
        let options = self.catalog_options();
        let items = self
            .list("list MCP resources", || {
                self.client.list_resources(&options)
            })
            .await?;
        Ok(items
            .into_iter()
            .filter_map(|v| v.as_object().cloned())
            .collect())
    }

    /// Lists MCP Skills without reading their files. Invalid entries are skipped independently, as upstream's
    /// `SkillsClient` is configured with `skipInvalid: true`.
    pub async fn skills(&self) -> Result<Vec<crate::skills::SkillEntry>, McpError> {
        if !self.client.skills_enabled() {
            return Ok(Vec::new());
        }
        let options = self.catalog_options();
        let items = self
            .list("list MCP skills", || self.client.list_skills(&options))
            .await?;
        Ok(items
            .into_iter()
            .filter_map(|item| match crate::skills::SkillEntry::from_value(item) {
                Ok(skill) => Some(skill),
                Err(reason) => {
                    tracing::warn!(server = %self.server, reason, "skipping invalid MCP skill");
                    None
                }
            })
            .collect())
    }

    /// Gets a skill by its `SKILL.md` URI, even when it wasn't present in `skills/list`.
    pub async fn get_skill(
        &self,
        uri: &str,
    ) -> Result<Option<crate::skills::SkillEntry>, McpError> {
        self.get_skill_for(uri, None).await
    }

    pub async fn get_skill_for(
        &self,
        uri: &str,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<Option<crate::skills::SkillEntry>, McpError> {
        if !self.client.skills_enabled() {
            return Ok(None);
        }
        let value = self
            .request(
                "get MCP skill",
                "skills/get",
                json!({"uri": uri}),
                false,
                elicitation,
            )
            .await?;
        let value = value.get("skill").cloned().unwrap_or(value);
        crate::skills::SkillEntry::from_value(value)
            .map(Some)
            .map_err(crate::skills::invalid_result)
    }

    /// Reads a manifest-listed file and verifies its declared byte count, SHA-256 digest, and (for `SKILL.md`) the
    /// published frontmatter before returning any content.
    pub async fn read_skill(
        &self,
        skill: &crate::skills::SkillEntry,
        reference: Option<&str>,
    ) -> Result<crate::skills::SkillFile, McpError> {
        self.read_skill_for(skill, reference, None).await
    }

    pub async fn read_skill_for(
        &self,
        skill: &crate::skills::SkillEntry,
        reference: Option<&str>,
        elicitation: Option<Arc<dyn ElicitationHandler>>,
    ) -> Result<crate::skills::SkillFile, McpError> {
        if !self.client.skills_enabled() {
            return Err(McpError::other(
                "MCP Skills are not enabled for this connection",
            ));
        }
        let resource = skill
            .resource(reference)
            .cloned()
            .ok_or_else(|| McpError::other("MCP skill file is not in the verified manifest"))?;
        let value = self
            .request(
                "read MCP skill file",
                "resources/read",
                json!({"uri": resource.uri}),
                false,
                elicitation,
            )
            .await?;
        crate::skills::read_verified(skill, &resource, value).map_err(crate::skills::invalid_result)
    }

    pub async fn resource_templates(&self) -> Result<Vec<Map<String, Value>>, McpError> {
        let options = self.catalog_options();
        let items = self
            .list("list MCP resource templates", || {
                self.client.list_resource_templates(&options)
            })
            .await?;
        Ok(items
            .into_iter()
            .filter_map(|v| v.as_object().cloned())
            .collect())
    }
}

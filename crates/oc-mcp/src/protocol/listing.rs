//! Paginated listing and the typed list/get/call helpers built on it.

use serde_json::{Value, json};

use crate::error::{McpError, SdkErrorCode};

use super::{Client, DEFAULT_LIST_MAX_PAGES, RequestOptions};

impl Client {
    /// `_listAllPages`: follows `nextCursor` (stopping on a repeated cursor) up to 64 pages.
    pub async fn list_all(
        &self,
        method: &str,
        key: &str,
        options: &RequestOptions,
    ) -> Result<Vec<Value>, McpError> {
        let first = self.request(method, None, options).await?;
        let mut items: Vec<Value> = first
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| {
                McpError::sdk(
                    SdkErrorCode::InvalidResult,
                    format!("Invalid result for {method}: {key} must be an array"),
                )
            })?;
        let mut cursor = first
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(String::from);
        let mut seen = std::collections::HashSet::new();
        let mut pages = 1;
        while let Some(c) = cursor.clone() {
            if seen.contains(&c) {
                break;
            }
            if pages >= DEFAULT_LIST_MAX_PAGES {
                return Err(McpError::sdk(
                    SdkErrorCode::ListPaginationExceeded,
                    format!(
                        "{method}: exceeded listMaxPages ({DEFAULT_LIST_MAX_PAGES}); server pagination did not terminate"
                    ),
                ));
            }
            seen.insert(c.clone());
            let page = self
                .request(method, Some(json!({"cursor": c})), options)
                .await?;
            if let Some(more) = page.get(key).and_then(Value::as_array) {
                items.extend(more.iter().cloned());
            }
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(String::from);
            pages += 1;
        }
        Ok(items)
    }

    fn has_capability(&self, key: &str) -> bool {
        self.server_capabilities
            .read()
            .as_ref()
            .and_then(|c| c.get(key))
            .is_some_and(|v| !v.is_null())
    }

    pub async fn list_tools(&self, options: &RequestOptions) -> Result<Vec<Value>, McpError> {
        if !self.has_capability("tools") {
            return Ok(vec![]);
        }
        // The listed tools are left unchecked here, so one malformed tool doesn't fail the whole list; the
        // connection checks and copies each one (`crate::tool_check`).
        self.list_all("tools/list", "tools", options).await
    }

    pub async fn list_prompts(&self, options: &RequestOptions) -> Result<Vec<Value>, McpError> {
        if !self.has_capability("prompts") {
            return Ok(vec![]);
        }
        self.list_all("prompts/list", "prompts", options).await
    }

    pub async fn list_resources(&self, options: &RequestOptions) -> Result<Vec<Value>, McpError> {
        if !self.has_capability("resources") {
            return Ok(vec![]);
        }
        self.list_all("resources/list", "resources", options).await
    }

    /// `skills/list` (SEP-2640): follows `nextCursor` and returns raw entries so the caller can skip invalid entries
    /// without failing the rest of the server's catalog. The extension is opt-in and only declared when `skills`
    /// was set in [`ClientConfig`].
    pub async fn list_skills(&self, options: &RequestOptions) -> Result<Vec<Value>, McpError> {
        if !self.has_capability("resources") {
            return Ok(vec![]);
        }
        self.list_all("skills/list", "skills", options).await
    }

    /// `skills/get` for a skill's `SKILL.md` URI. Returns the server's raw entry; validation is performed by
    /// `crate::skills::SkillEntry` before it is exposed to callers.
    pub async fn get_skill(&self, uri: &str, options: &RequestOptions) -> Result<Value, McpError> {
        self.request("skills/get", Some(json!({"uri": uri})), options)
            .await
    }

    /// Reads a skill file through the standard Resources API. Manifest membership, size, digest, and SKILL.md
    /// frontmatter verification are performed by `crate::skills::read_verified`.
    pub async fn read_skill_file(
        &self,
        uri: &str,
        options: &RequestOptions,
    ) -> Result<Value, McpError> {
        self.request("resources/read", Some(json!({"uri": uri})), options)
            .await
    }

    pub async fn list_resource_templates(
        &self,
        options: &RequestOptions,
    ) -> Result<Vec<Value>, McpError> {
        if !self.has_capability("resources") {
            return Ok(vec![]);
        }
        self.list_all("resources/templates/list", "resourceTemplates", options)
            .await
    }

    pub fn has_resources(&self) -> bool {
        self.has_capability("resources")
    }

    /// Whether MCP Skills were opted in and this server advertised Resources.
    pub fn skills_enabled(&self) -> bool {
        self.config.skills && self.has_resources()
    }

    /// `Client.callTool`. The result is not checked against the tool's `outputSchema`: servers return results that
    /// miss or break their own schema, and failing the call would report a completed action as failed.
    pub async fn call_tool(
        &self,
        params: Value,
        options: &RequestOptions,
    ) -> Result<Value, McpError> {
        self.request("tools/call", Some(params), options).await
    }

    /// `Client.close()`.
    pub async fn close(&self) {
        self.transport.close().await;
    }
}

//! MCP manager catalog operations.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::connection::Connection;
use crate::error::McpError;
use crate::types::{
    Prompt, PromptResult, Resource, ResourceCatalog, ResourceContent, ResourceContentPart,
    ResourceTemplate, Tool, ToolResult,
};

use super::{Entry, ManagerError, McpManager, locale_cmp, merge_catalogs, unavailable_message};

impl McpManager {
    /// The tools the session tool registry lists (`tool/mcp.ts`): read once when first needed (after the servers'
    /// first connection attempts settled), then again only once `ToolsChanged` events have settled for
    /// [`super::TOOLS_DEBOUNCE`]. A step that starts right after a server went away still lists its tools.
    pub fn registered_tools(&self) -> Vec<Tool> {
        self.inner
            .registered
            .lock()
            .get_or_insert_with(|| self.tools())
            .clone()
    }

    /// All connected tools sorted by server, then name. Attached clients contribute the tools of the top connection of
    /// each name; like [`McpManager::call_tool`], an attached client's tool shadows a configured server's tool of the
    /// same name.
    pub fn tools(&self) -> Vec<Tool> {
        let clients: Vec<Tool> = self
            .inner
            .attached
            .lock()
            .values()
            .filter_map(|stack| stack.last().map(|top| top.tools.lock().clone()))
            .flatten()
            .collect();
        let shadowed: std::collections::HashSet<(&str, &str)> = clients
            .iter()
            .map(|t| (t.server.as_str(), t.name.as_str()))
            .collect();
        let mut tools: Vec<Tool> = self
            .inner
            .entries
            .lock()
            .iter()
            .flat_map(|(name, e)| e.tools(name))
            .filter(|t| !shadowed.contains(&(t.server.as_str(), t.name.as_str())))
            .collect();
        tools.extend(clients.iter().cloned());
        tools.sort_by(|a, b| {
            locale_cmp(&a.server, &b.server).then_with(|| locale_cmp(&a.name, &b.name))
        });
        tools
    }

    /// Calls a tool; waits for the server's startup to settle first.
    pub async fn call_tool(
        &self,
        server: &str,
        name: &str,
        args: Option<Value>,
        session_id: Option<&str>,
    ) -> Result<ToolResult, ManagerError> {
        // An attached client owns the tools it lists, even when a configured server shares its name, and owns its
        // name outright when no configured server has it.
        let client = self
            .inner
            .attached
            .lock()
            .get(server)
            .and_then(|stack| stack.last().cloned());
        if let Some(client) = client
            && (client.tools.lock().iter().any(|t| t.name == name) || self.entry(server).is_none())
        {
            let result = client
                .connection
                .call_tool(name, args, session_id)
                .await
                .map_err(|error| ManagerError::ToolCall {
                    server: server.to_string(),
                    tool: name.to_string(),
                    message: format!("MCP tool \"{name}\" on client \"{server}\" failed: {error}"),
                })?;
            return Ok(ToolResult {
                server: server.to_string(),
                tool: name.to_string(),
                is_error: result.is_error,
                structured: result.structured,
                content: result.content,
            });
        }
        let entry = self.require(server)?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Err(ManagerError::ToolCall {
                server: server.to_string(),
                tool: name.to_string(),
                message: unavailable_message(server, &entry.status()),
            });
        };
        let result = entry
            .conn()
            .recovering(connection, |c, elicitation| {
                let args = args.clone();
                async move { c.call_tool_for(name, args, session_id, elicitation).await }
            })
            .await
            .map_err(|error| ManagerError::ToolCall {
                server: server.to_string(),
                tool: name.to_string(),
                message: format!("MCP tool \"{name}\" on server \"{server}\" failed: {error}"),
            })?;
        Ok(ToolResult {
            server: server.to_string(),
            tool: name.to_string(),
            is_error: result.is_error,
            structured: result.structured,
            content: result.content,
        })
    }

    /// Each connected server's trimmed, non-empty `instructions`, sorted by server.
    pub fn instructions(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .inner
            .entries
            .lock()
            .iter()
            .filter_map(|(name, e)| {
                e.connection()
                    .and_then(|c| c.instructions())
                    .map(|i| (name.clone(), i))
            })
            .collect();
        out.sort_by(|a, b| locale_cmp(&a.0, &b.0));
        out
    }

    /// All prompts sorted by server, then name.
    pub fn prompts(&self) -> Vec<Prompt> {
        let mut prompts: Vec<Prompt> = self
            .inner
            .entries
            .lock()
            .iter()
            .flat_map(|(name, e)| e.prompts(name))
            .collect();
        prompts.sort_by(|a, b| {
            locale_cmp(&a.server, &b.server).then_with(|| locale_cmp(&a.name, &b.name))
        });
        prompts
    }

    /// `prompts/get`; `Ok(None)` without a client or on any error.
    pub async fn prompt(
        &self,
        server: &str,
        name: &str,
        args: Option<IndexMap<String, String>>,
    ) -> Result<Option<PromptResult>, ManagerError> {
        let entry = self.require(server)?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Ok(None);
        };
        let result = entry
            .conn()
            .recovering(connection, |c, elicitation| {
                let args = args.clone();
                async move { c.prompt_for(name, args.as_ref(), elicitation).await }
            })
            .await;
        let Ok(Value::Object(raw)) = result else {
            return Ok(None);
        };
        Ok(Some(PromptResult {
            server: server.to_string(),
            name: name.to_string(),
            description: raw
                .get("description")
                .and_then(Value::as_str)
                .map(String::from),
            messages: raw
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            raw,
        }))
    }

    async fn load_catalog(
        &self,
        name: &str,
        entry: &Arc<Entry>,
        connection: Arc<Connection>,
    ) -> Result<ResourceCatalog, McpError> {
        let (resources, templates) = entry
            .conn()
            .recovering(connection, |c, _| async move {
                // Some servers declare resources without implementing template listing.
                let (resources, templates) = tokio::join!(c.resources(), c.resource_templates());
                Ok((resources?, templates.unwrap_or_default()))
            })
            .await?;
        let s = |v: &serde_json::Map<String, Value>, k: &str| {
            v.get(k).and_then(Value::as_str).map(String::from)
        };
        Ok(ResourceCatalog {
            resources: resources
                .iter()
                .map(|r| Resource {
                    server: name.to_string(),
                    name: s(r, "name").unwrap_or_default(),
                    uri: s(r, "uri").unwrap_or_default(),
                    description: s(r, "description"),
                    mime_type: s(r, "mimeType"),
                })
                .collect(),
            templates: templates
                .iter()
                .map(|t| ResourceTemplate {
                    server: name.to_string(),
                    name: s(t, "name").unwrap_or_default(),
                    uri_template: s(t, "uriTemplate").unwrap_or_default(),
                    description: s(t, "description"),
                    mime_type: s(t, "mimeType"),
                })
                .collect(),
        })
    }

    /// Merged catalog of every connected server; per-server failures yield an empty catalog.
    pub async fn resource_catalog(&self) -> ResourceCatalog {
        let entries: Vec<(String, Arc<Entry>)> = self
            .inner
            .entries
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let futures = entries.into_iter().map(|(name, entry)| async move {
            match entry.connection() {
                Some(c) => self
                    .load_catalog(&name, &entry, c)
                    .await
                    .unwrap_or_default(),
                None => ResourceCatalog::default(),
            }
        });
        merge_catalogs(futures::future::join_all(futures).await)
    }

    /// Catalog of one server (errors propagate).
    pub async fn resources(&self, server: &str) -> Result<ResourceCatalog, McpError> {
        let entry = self
            .require(server)
            .map_err(|e| McpError::other(e.to_string()))?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Ok(ResourceCatalog::default());
        };
        Ok(merge_catalogs(vec![
            self.load_catalog(server, &entry, connection).await?,
        ]))
    }

    /// Lists the skills from every connected server. Individual unavailable servers do not prevent results from the
    /// remaining catalog, and no resource bodies are read during discovery.
    pub async fn skills(&self) -> Vec<crate::skills::McpSkill> {
        if !self.inner.options.mcp_skills {
            return Vec::new();
        }
        let entries: Vec<(String, Arc<Entry>)> = self
            .inner
            .entries
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let futures = entries.into_iter().map(|(server, entry)| async move {
            entry.await_startup().await;
            let Some(connection) = entry.connection() else {
                return Vec::new();
            };
            let Ok(skills) = entry
                .conn()
                .recovering(connection, |client, _| async move { client.skills().await })
                .await
            else {
                return Vec::new();
            };
            skills
                .into_iter()
                .map(|entry| crate::skills::McpSkill {
                    server: server.clone(),
                    entry,
                })
                .collect::<Vec<_>>()
        });
        futures::future::join_all(futures)
            .await
            .into_iter()
            .flatten()
            .collect()
    }

    /// Resolves a skill by its `SKILL.md` URI, whether or not it appeared in `skills/list`.
    pub async fn get_skill(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Option<crate::skills::McpSkill>, McpError> {
        if !self.inner.options.mcp_skills {
            return Ok(None);
        }
        let entry = self
            .require(server)
            .map_err(|error| McpError::other(error.to_string()))?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Ok(None);
        };
        let uri = uri.to_string();
        entry
            .conn()
            .recovering(connection, |client, elicitation| {
                let uri = uri.clone();
                async move { client.get_skill_for(&uri, elicitation).await }
            })
            .await
            .map(|entry| {
                entry.map(|entry| crate::skills::McpSkill {
                    server: server.to_string(),
                    entry,
                })
            })
    }

    /// Reads a file declared by an MCP skill and checks it against the entry before returning the bytes or body.
    pub async fn read_skill(
        &self,
        server: &str,
        skill: &crate::skills::SkillEntry,
        reference: Option<&str>,
    ) -> Result<crate::skills::SkillFile, McpError> {
        if !self.inner.options.mcp_skills {
            return Err(McpError::other("MCP Skills are not enabled"));
        }
        let entry = self
            .require(server)
            .map_err(|error| McpError::other(error.to_string()))?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Err(McpError::other(format!(
                "MCP server {server} is not connected"
            )));
        };
        let skill = skill.clone();
        let reference = reference.map(str::to_string);
        entry
            .conn()
            .recovering(connection, move |client, elicitation| {
                let skill = skill.clone();
                let reference = reference.clone();
                async move {
                    client
                        .read_skill_for(&skill, reference.as_deref(), elicitation)
                        .await
                }
            })
            .await
    }

    /// `resources/read`; `Ok(None)` when not connected or the server lacks resources.
    pub async fn read_resource(
        &self,
        server: &str,
        uri: &str,
    ) -> Result<Option<ResourceContent>, McpError> {
        let entry = self
            .require(server)
            .map_err(|e| McpError::other(e.to_string()))?;
        entry.await_startup().await;
        let Some(connection) = entry.connection() else {
            return Ok(None);
        };
        let result = entry
            .conn()
            .recovering(connection, |c, elicitation| async move {
                c.read_resource_for(uri, elicitation).await
            })
            .await?;
        let Some(result) = result else {
            return Ok(None);
        };
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(String::from);
        let contents = result
            .get("contents")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|part| {
                if part.get("text").is_some() {
                    ResourceContentPart::Text {
                        uri: s(part, "uri").unwrap_or_default(),
                        text: s(part, "text").unwrap_or_default(),
                        mime_type: s(part, "mimeType"),
                    }
                } else {
                    ResourceContentPart::Blob {
                        uri: s(part, "uri").unwrap_or_default(),
                        blob: s(part, "blob").unwrap_or_default(),
                        mime_type: s(part, "mimeType"),
                    }
                }
            })
            .collect();
        Ok(Some(ResourceContent {
            server: server.to_string(),
            uri: uri.to_string(),
            contents,
        }))
    }
}

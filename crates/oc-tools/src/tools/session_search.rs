//! `core/src/tool/plugin/session-search.ts` 2.4.2, only with `sqlite_fts`.
use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

pub const PLUGIN: &str = "opencode.tool.session-search";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Search,
    Read,
}
pub struct SessionSearchTool {
    kind: Kind,
}
pub fn tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(SessionSearchTool { kind: Kind::Search }),
        Arc::new(SessionSearchTool { kind: Kind::Read }),
    ]
}
fn search_schema() -> Value {
    json!({
        "type":"object","properties":{
            "query":{"type":"string","description":"Distinctive keywords, names, numbers or phrases. Omit to list sessions."},
            "scope":{"type":"string","enum":["project","all"],"description":"Which sessions to cover: \"project\" (default) for this project, \"all\" for every project."},
            "sessionID":{"type":"string","pattern":"^ses","description":"Search only inside this session, in any project."},
            "directory":{"type":"string","description":"Only sessions in this directory or below it."},
            "subagents":{"type":"boolean","description":"When listing, include subagent sessions (default false). Searches include them by default."},
            "limit":{"type":"integer","description":"Max sessions. Default 5 when searching (max 20), 20 when listing (max 100)."},
            "offset":{"type":"integer","minimum":0,"description":"When listing, skip this many sessions."}
        },"additionalProperties":false
    })
}
fn read_schema() -> Value {
    json!({
        "type":"object","properties":{
            "sessionID":{"type":"string","pattern":"^ses","description":"Session to read."},
            "messageID":{"type":"string","pattern":"^msg","description":"Anchor message, from session.search or a cursor. Omit to start from the newest or oldest message."},
            "direction":{"type":"string","enum":["around","before","after"],"description":"Which messages to read relative to the anchor (default \"around\"). Without messageID, \"around\" and \"before\" read the newest messages and \"after\" the oldest."},
            "limit":{"type":"integer","description":"Number of messages. Default 7, at most 50."},
            "full":{"type":"boolean","description":"Show each tool call's full input, output and error, and include system messages. Default false."}
        },"required":["sessionID"],"additionalProperties":false
    })
}
fn search_output() -> Value {
    json!({
        "type":"object","properties":{
            "next":{"anyOf":[{"type":"number"},{"type":"null"}]},
            "results":{"type":"array","items":{
                "type":"object","properties":{
                    "sessionID":{"type":"string","pattern":"^ses"},"title":{"type":"string"},
                    "directory":{"type":"string"},"created":{"type":"string"},"updated":{"type":"string"},
                    "parentID":{"type":"string","pattern":"^ses"},
                    "matches":{"type":"array","items":{
                        "type":"object","properties":{
                            "messageID":{"type":"string","pattern":"^msg"},"type":{"type":"string"},"time":{"type":"string"},"snippet":{"type":"string"}
                        },"required":["type","time","snippet"],"additionalProperties":false
                    }}
                },"required":["sessionID","title","directory","created","updated","matches"],"additionalProperties":false
            }},
            "sessions":{"type":"array","items":{
                "type":"object","properties":{
                    "sessionID":{"type":"string","pattern":"^ses"},"title":{"type":"string"},"directory":{"type":"string"},
                    "created":{"type":"string"},"updated":{"type":"string"},"parentID":{"type":"string","pattern":"^ses"}
                },"required":["sessionID","title","directory","created","updated"],"additionalProperties":false
            }}
        },"additionalProperties":false
    })
}
fn read_output() -> Value {
    json!({
        "type":"object","properties":{
            "session":{"type":"object","properties":{
                "sessionID":{"type":"string","pattern":"^ses"},"title":{"type":"string"},"directory":{"type":"string"},
                "created":{"type":"string"},"updated":{"type":"string"},"parentID":{"type":"string","pattern":"^ses"}
            },"required":["sessionID","title","directory","created","updated"],"additionalProperties":false},
            "older":{"type":"string","pattern":"^msg"},"newer":{"type":"string","pattern":"^msg"},
            "messages":{"type":"array","items":{"type":"object","properties":{
                "messageID":{"type":"string","pattern":"^msg"},"type":{"type":"string"},"time":{"type":"string"},"text":{"type":"string"},
                "calls":{"type":"array","items":{"anyOf":[{"type":"string"},{"type":"object","properties":{
                    "name":{"type":"string"},"status":{"type":"string"},"input":{"type":"string"},"output":{"type":"string"},"error":{"type":"string"}
                },"required":["name","status"],"additionalProperties":false}]}}
            },"required":["messageID","type","time"],"additionalProperties":false}}
        },"required":["session","messages"],"additionalProperties":false
    })
}
#[async_trait]
impl Tool for SessionSearchTool {
    fn name(&self) -> &str {
        match self.kind {
            Kind::Search => "search",
            Kind::Read => "read",
        }
    }
    fn options(&self) -> ToolOptions {
        ToolOptions::codemode("opencode.session")
    }
    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        match self.kind{
        Kind::Search=>ToolDefinition::new("opencode_session_search",
            "Find the user's past sessions, in this project unless scope is \"all\". With query: full-text search over session titles, user and assistant messages, and compaction summaries. Matches any query word, ranked so messages with more and rarer words come first; supports \"exact phrase\", prefix*, AND, OR, NOT. Returns the best-matching sessions with up to 3 snippets and messageIDs each. Without query: lists sessions, most recently updated first. Filter either way by directory. Follow up with opencode.session.read({ sessionID, messageID }).",search_schema()).with_output(Some(search_output())),
        Kind::Read=>ToolDefinition::new("opencode_session_read",
            "Read messages from one session, including history from before compaction. With messageID (from opencode.session.search), returns messages around it; direction \"before\" or \"after\" reads only one side. Without messageID, reads the newest messages, or the oldest with direction \"after\". Tool calls are one-line summaries in calls unless full is true. To keep reading, pass older as messageID with direction \"before\", or newer with direction \"after\"; pages never repeat.",read_schema()).with_output(Some(read_output())),
    }
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let output = match self.kind {
            Kind::Search => ctx.host.session_search(input, &ctx.project_id).await,
            Kind::Read => ctx.host.session_read(input).await,
        }
        .map_err(|message| ToolError::with_cause(message.clone(), ErrorCause::Error(message)))?;
        Ok(ToolResult {
            output: Some(output),
            content: Vec::new(),
            metadata: None,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_schemas_and_availability() {
        let names: Vec<_> = tools()
            .iter()
            .map(|t| t.definition(&DefinitionContext::default()).name)
            .collect();
        assert_eq!(names, ["opencode_session_search", "opencode_session_read"]);
        assert!(tools().iter().all(|t| t.options().namespace.as_deref()
            == Some("opencode.session")
            && t.options().codemode));
        let search = search_schema();
        assert_eq!(search["properties"]["offset"]["minimum"], 0);
        let read = read_schema();
        assert_eq!(read["required"], json!(["sessionID"]));
    }
}

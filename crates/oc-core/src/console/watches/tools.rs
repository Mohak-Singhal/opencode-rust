//! The `watch.*` tools.

use std::sync::Arc;

use async_trait::async_trait;
use oc_tools::tool::{DefinitionContext, Namespace, ToolOptions};
use oc_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use once_cell::sync::Lazy;
use serde_json::{Map, Value, json};

use super::{MAX_DESCRIPTION, Member, NAMESPACE, NAMESPACE_DESCRIPTION, member};
use crate::console::watches::api::{Failure, call, create, expect_ok, invalid, list, request};
use crate::console::watches::describe::{js_regex, label};

// ---- the tools ----------------------------------------------------------------------------------

/// The tools' JSON Schemas as upstream's `definition` emits them (`scripts/console-watch-schemas.ts`).
pub(super) static SCHEMAS: Lazy<Vec<(String, Value, Value)>> = Lazy::new(|| {
    let list: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../assets/console/watch-tools.json"
    ))
    .expect("console watch tool schemas");
    list.into_iter()
        .map(|v| {
            (
                v["name"].as_str().unwrap_or_default().to_string(),
                v.get("inputSchema").cloned().unwrap_or(Value::Null),
                v.get("outputSchema").cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Watch,
    Unwatch,
    Watches,
    Events,
}

impl Kind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Kind::Watch => "watch",
            Kind::Unwatch => "unwatch",
            Kind::Watches => "watches",
            Kind::Events => "events",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Kind::Watch => {
                "Wake this session when a Slack thread or a GitHub pull request, issue, commit or Actions run gets a reply or changes status, or one of the workspace's MCP servers sends an event `events` lists. Slack and GitHub writes through OpenCode Console, `gh pr create` and `git push` are already watched, a pull request's checks included, so don't watch what you just made (the session is told if Console refuses). Use it for anything else, such as a deploy's Actions run, `gh workflow run` or a link the user shared. People often answer a Slack post in the channel rather than its thread, so after each top-level post the channel's new top-level messages are watched for 15 minutes too. The session wakes with the update, so don't poll. Calling `watch` again for the same target, or the same server, event and arguments, updates the existing watch and returns its ID with a renewed expiry instead of creating another. `unattended: true` on an existing watch applies immediately; the flag belongs to that watch ID, so omitting it or passing false on a later call leaves it unchanged."
            }
            Kind::Unwatch => {
                "Stop a watch this session keeps, by the ID `watches` lists, when the user asks. Watches end on their own and finished pull requests wind down by themselves, so don't unwatch to tidy up or quiet updates."
            }
            Kind::Watches => {
                "List what this session watches, with each watch's ID and when it ends."
            }
            Kind::Events => {
                "List the event types `watch` can follow on the workspace's MCP servers, with each one's server, name, description and input schema."
            }
        }
    }
}

/// The namespace and tools location `location` offers while it watches (`ctx.tool.transform`).
pub fn tools(location: &str) -> Option<(Namespace, Vec<Arc<dyn Tool>>)> {
    let member = member(location)?;
    let tools = [Kind::Watch, Kind::Unwatch, Kind::Watches, Kind::Events]
        .into_iter()
        .map(|kind| {
            Arc::new(WatchTool {
                kind,
                member: member.clone(),
            }) as Arc<dyn Tool>
        })
        .collect();
    Some((
        Namespace {
            name: NAMESPACE.into(),
            description: NAMESPACE_DESCRIPTION.into(),
        },
        tools,
    ))
}

/// Whether a tool is one of the `console_watch` tools (plugin `opencode.provider.opencode`).
pub fn is_watch_tool(tool: &dyn Tool) -> bool {
    tool.options().namespace.as_deref() == Some(NAMESPACE)
}

pub(super) struct WatchTool {
    pub(super) kind: Kind,
    pub(super) member: Arc<Member>,
}

pub(super) fn text(content: String) -> Vec<oc_schema::types::ToolContent> {
    vec![oc_schema::types::ToolContent::Text { text: content }]
}

/// An optional input field: a missing or null value is none.
pub(super) fn field<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.get(key).filter(|v| !v.is_null())
}

impl WatchTool {
    pub(super) async fn run(&self, input: Value, ctx: &ToolContext) -> Result<ToolResult, Failure> {
        let member = &self.member;
        let session = ctx.session_id.as_str();
        match self.kind {
            Kind::Watch => {
                // A link or shorthand, or one event type of a server with its arguments; never both.
                let (target, server, event) = (
                    field(&input, "target"),
                    field(&input, "server"),
                    field(&input, "event"),
                );
                let mut body = Map::new();
                match (target, server, event) {
                    (Some(target), None, None) => {
                        body.insert("target".into(), target.clone());
                    }
                    (None, Some(server), Some(event)) => {
                        body.insert("server".into(), server.clone());
                        body.insert("event".into(), event.clone());
                        body.insert(
                            "arguments".into(),
                            field(&input, "arguments")
                                .cloned()
                                .unwrap_or_else(|| json!({})),
                        );
                    }
                    _ => {
                        return Err(Failure::Refused {
                            message: "watch takes a target, or a server and event with the event's arguments, not both".into(),
                            status: 0,
                        });
                    }
                }
                if let Some(minutes) = field(&input, "minutes") {
                    body.insert("minutes".into(), minutes.clone());
                }
                if let Some(unattended) = field(&input, "unattended") {
                    body.insert("unattended".into(), unattended.clone());
                }
                let watch = create(member, session, body).await?;
                let content = format!(
                    "Watching {} until {} ({}). This session wakes when it changes.",
                    label(&watch),
                    watch["expiresAt"].as_str().unwrap_or_default(),
                    watch["id"].as_str().unwrap_or_default()
                );
                Ok(ToolResult {
                    output: Some(watch),
                    content: text(content),
                    metadata: None,
                })
            }
            Kind::Unwatch => {
                let id = input
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let owned = list(member).await?.iter().any(|w| {
                    w["id"].as_str() == Some(id.as_str())
                        && w["sessionID"].as_str() == Some(session)
                });
                if !owned {
                    return Err(Failure::Refused {
                        message: format!("This session has no watch {id}"),
                        status: 0,
                    });
                }
                let path = format!(
                    "/api/event-watches/{}",
                    crate::console::config::encode_uri_component(&id)
                );
                let response = call(member, reqwest::Method::DELETE, &path, None)
                    .await
                    .map_err(Failure::Unanswered)?;
                expect_ok(response)?;
                Ok(ToolResult {
                    output: Some(json!({ "id": id, "removed": true })),
                    content: text(format!("Stopped watch {id}.")),
                    metadata: None,
                })
            }
            Kind::Watches => {
                let watches: Vec<Value> = list(member)
                    .await?
                    .into_iter()
                    .filter(|w| w["sessionID"].as_str() == Some(session))
                    .collect();
                let content = if watches.is_empty() {
                    "This session watches nothing.".to_string()
                } else {
                    watches
                        .iter()
                        .map(|w| {
                            format!(
                                "{}: {} until {}",
                                w["id"].as_str().unwrap_or_default(),
                                label(w),
                                w["expiresAt"].as_str().unwrap_or_default()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(ToolResult {
                    output: Some(json!({ "watches": watches })),
                    content: text(content),
                    metadata: None,
                })
            }
            Kind::Events => {
                let answer = request(
                    member,
                    reqwest::Method::GET,
                    "/api/event-watches/types",
                    None,
                )
                .await?;
                let types = decode_types(&answer).ok_or_else(|| invalid("{ types }"))?;
                let content = if types.is_empty() {
                    "No event types to watch: connect a server that offers them in Extensions."
                        .to_string()
                } else {
                    types
                        .iter()
                        .map(|t| {
                            let description = t
                                .get("description")
                                .and_then(Value::as_str)
                                .map(|d| format!(": {d}"))
                                .unwrap_or_default();
                            format!(
                                "{} {}{description} Arguments: {}",
                                t["server"].as_str().unwrap_or_default(),
                                t["name"].as_str().unwrap_or_default(),
                                crate::v1_import::js_stringify(&t["inputSchema"])
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                Ok(ToolResult {
                    output: Some(json!({ "types": types })),
                    content: text(content),
                    metadata: None,
                })
            }
        }
    }
}

/// Each event type on one line, with what `watch` needs; a server's description is cut short.
pub(super) fn decode_types(answer: &Value) -> Option<Vec<Value>> {
    answer
        .get("types")?
        .as_array()?
        .iter()
        .map(|t| {
            let server = t.get("server")?.as_str()?;
            let name = t.get("name")?.as_str()?;
            let description = match t.get("description") {
                None => None,
                Some(Value::String(d)) => Some(d.as_str()),
                Some(_) => return None,
            };
            let input = t.get("inputSchema")?.as_object()?;
            let mut out = Map::new();
            out.insert("server".into(), json!(server));
            out.insert("name".into(), json!(name));
            if let Some(description) = description.map(short_description).filter(|d| !d.is_empty())
            {
                out.insert("description".into(), json!(description));
            }
            out.insert("inputSchema".into(), Value::Object(input.clone()));
            Some(Value::Object(out))
        })
        .collect()
}

/// `description.replace(/\s+/g, " ").trim().slice(0, 300)`.
pub(super) fn short_description(description: &str) -> String {
    static SPACES: Lazy<regex::Regex> = Lazy::new(|| js_regex(r"\s+"));
    let spaced = SPACES.replace_all(description, " ");
    let trimmed = oc_tools::util::js::trim(&spaced);
    crate::claude_agent::js::utf16_prefix(trimmed, MAX_DESCRIPTION)
}

#[async_trait]
impl Tool for WatchTool {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            namespace: Some(NAMESPACE.into()),
            permission: None,
            codemode: true,
            pinned: self.kind == Kind::Watch,
        }
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        let (input, output) = SCHEMAS
            .iter()
            .find(|(n, _, _)| n == self.kind.name())
            .map(|(_, i, o)| (i.clone(), o.clone()))
            .unwrap_or((json!({"type": "object"}), Value::Null));
        ToolDefinition::new(self.kind.name(), self.kind.description(), input)
            .with_output(Some(output))
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        self.run(input, &ctx)
            .await
            .map_err(|failure| match failure {
                // A refusal without a Console status (the tool's own check) carries no metadata.
                Failure::Refused { message, status: 0 } => ToolError::new(message),
                other => other.tool_error(),
            })
    }
}

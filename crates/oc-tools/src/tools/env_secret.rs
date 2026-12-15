//! `request_secret` (`core/src/tool/plugin/env-secret.ts`, 2.5.1): asks the
//! user to store a named environment secret via the write-only Secrets UI;
//! the value itself never travels through the tool call.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::{FormField, FormOption, FormRequest, FormResponse};
use crate::tool::{
    DefinitionContext, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions, ToolResult,
    decode, meta,
};

pub const NAME: &str = "request_secret";

pub const DESCRIPTION: &str = "Request a named environment secret (such as an API key) from the user via a masked, write-only UI prompt.\nUse this tool when a command or task requires an environment variable secret (e.g. ELEVENLABS_API_KEY) that is not currently configured.\nThe user enters the secret directly into OpenCode's local secret store; this tool returns only confirmation that it is set and injected into shell commands (outputs are best-effort scrubbed).";

#[derive(Debug, Deserialize)]
struct Input {
    name: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn fallback_message(name: &str, reason: Option<&str>) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(reason) = reason {
        lines.push(reason.to_string());
    }
    lines.push(format!(
        "Add {name} in OpenCode Secrets: in the desktop app, open Settings \u{203a} Secrets or type /secret {name} in the composer. Don't paste the value here."
    ));
    lines.join("\n\n")
}

fn find_effective<'a>(items: &'a [(String, String)], target: &str) -> Option<&'a (String, String)> {
    items
        .iter()
        .find(|(name, scope)| name == target && scope == "project")
        .or_else(|| {
            items
                .iter()
                .find(|(name, scope)| name == target && scope == "global")
        })
}

fn outcome(name: &str, status: &str, scope: &str) -> (String, Value, oc_schema::Metadata) {
    let content = format!("{name} is now set ({scope} scope) and available in shell commands.");
    let content = if status == "already_set" {
        format!("{name} is already set ({scope} scope) and available in shell commands.")
    } else {
        content
    };
    (
        content,
        json!({ "name": name, "status": status, "scope": scope }),
        meta(vec![
            ("name", json!(name)),
            ("scope", json!(scope)),
            ("status", json!(status)),
        ]),
    )
}

pub struct EnvSecretTool;

#[async_trait]
impl Tool for EnvSecretTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions::direct()
    }

    fn definition(&self, _ctx: &DefinitionContext) -> ToolDefinition {
        super::definition(
            NAME,
            DESCRIPTION,
            include_str!("../../schemas/request_secret.json"),
        )
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let input: Input = decode(input)?;
        super::assert(
            &ctx,
            NAME,
            vec![input.name.clone()],
            Some(vec!["*".to_string()]),
            None,
        )
        .await
        .map_err(|_| ToolError::new(format!("Permission denied: {NAME}")))?;
        let summaries = ctx
            .host
            .env_secret_summaries(&ctx.project_id)
            .await
            .map_err(ToolError::new)?;
        if let Some(existing) = find_effective(&summaries, &input.name) {
            let (content, output, metadata) = outcome(&existing.0, "already_set", &existing.1);
            return Ok(ToolResult::text(content)
                .with_output(output)
                .with_metadata(metadata));
        }
        let default_scope = input.scope.as_deref().unwrap_or("project");
        let mut metadata = serde_json::Map::new();
        metadata.insert("kind".into(), json!("env-secret"));
        metadata.insert(
            "message".into(),
            json!(fallback_message(&input.name, input.reason.as_deref())),
        );
        metadata.insert("name".into(), json!(input.name));
        if let Some(reason) = &input.reason {
            metadata.insert("reason".into(), json!(reason));
        }
        metadata.insert("defaultScope".into(), json!(default_scope));
        metadata.insert("projectID".into(), json!(ctx.project_id));
        metadata.insert(
            "tool".into(),
            json!({ "messageID": ctx.message_id, "id": ctx.call_id }),
        );
        let response = ctx
            .host
            .ask_form(FormRequest {
                session_id: ctx.session_id.clone(),
                title: format!("Provide {}", input.name),
                metadata,
                fields: vec![
                    FormField {
                        key: "status".to_string(),
                        title: Some("Status".to_string()),
                        description: Some(format!(
                            "Choose Done once {} is added in OpenCode Secrets.",
                            input.name
                        )),
                        kind: "string".to_string(),
                        required: Some(true),
                        options: vec![
                            FormOption {
                                value: "saved".to_string(),
                                label: "Done, it is added".to_string(),
                                description: None,
                            },
                            FormOption {
                                value: "skipped".to_string(),
                                label: "Not now".to_string(),
                                description: None,
                            },
                        ],
                        custom: false,
                    },
                    FormField {
                        key: "scope".to_string(),
                        title: Some("Scope".to_string()),
                        description: None,
                        kind: "string".to_string(),
                        required: None,
                        options: vec![
                            FormOption {
                                value: "project".to_string(),
                                label: "Project".to_string(),
                                description: None,
                            },
                            FormOption {
                                value: "global".to_string(),
                                label: "Global".to_string(),
                                description: None,
                            },
                        ],
                        custom: false,
                    },
                ],
            })
            .await
            .map_err(ToolError::new)?;
        let answer = match response {
            FormResponse::Cancelled { message } => {
                return Err(ToolError::new(message.unwrap_or_else(|| {
                    format!(
                        "The secret request for {} was cancelled before a value was provided.",
                        input.name
                    )
                }))
                .with_metadata(meta(vec![
                    ("name", json!(input.name)),
                    ("cancelled", json!(true)),
                ])));
            }
            FormResponse::Answered(answer) => answer,
        };
        if answer.get("status").and_then(Value::as_str) == Some("skipped") {
            return Err(ToolError::new(format!(
                "The user chose not to provide {} now.",
                input.name
            ))
            .with_metadata(meta(vec![
                ("name", json!(input.name)),
                ("skipped", json!(true)),
            ])));
        }
        // Re-read the store to verify the secret was actually persisted via
        // the write-only API.
        let summaries = ctx
            .host
            .env_secret_summaries(&ctx.project_id)
            .await
            .map_err(ToolError::new)?;
        let Some(saved) = find_effective(&summaries, &input.name) else {
            return Err(ToolError::new(format!(
                "{} is still not set. The user has to add it in OpenCode Secrets (the desktop app's Settings \u{203a} Secrets, or /secret {} in its composer) before shell commands can use it.",
                input.name, input.name
            )));
        };
        let (content, output, metadata) = outcome(&saved.0, "set", &saved.1);
        Ok(ToolResult::text(content)
            .with_output(output)
            .with_metadata(metadata))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{FormRequest, FormResponse, PermissionError, PermissionRequest, ToolHost};
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio_util::sync::CancellationToken;

    struct FakeHost {
        summaries: StdMutex<Vec<(String, String)>>,
        permission_error: Option<PermissionError>,
        form_response: FormResponse,
        adds_on_form: Option<(String, String)>,
    }

    #[async_trait]
    impl ToolHost for FakeHost {
        async fn ask_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
            match &self.permission_error {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            }
        }

        async fn ask_form(&self, _request: FormRequest) -> Result<FormResponse, String> {
            if let Some(entry) = &self.adds_on_form {
                self.summaries.lock().unwrap().push(entry.clone());
            }
            Ok(self.form_response.clone())
        }

        async fn env_secret_summaries(
            &self,
            _project_id: &str,
        ) -> Result<Vec<(String, String)>, String> {
            Ok(self.summaries.lock().unwrap().clone())
        }
    }

    fn ctx(host: Arc<dyn ToolHost>) -> ToolContext {
        let root = std::env::temp_dir();
        ToolContext {
            automation_id: None,
            session_id: "ses_test".into(),
            message_id: "msg_test".into(),
            call_id: "call_test".into(),
            agent: "build".into(),
            directory: root.clone(),
            worktree: root,
            project_id: "prj_test".into(),
            workspace_id: None,
            global: Arc::new(oc_util::Global::resolve()),
            cancel: CancellationToken::new(),
            stop: crate::tool::Stop::none(),
            progress: Arc::new(|_| {}),
            config: Arc::new(crate::tool::ToolConfig::default()),
            host,
            codemode: false,
        }
    }

    fn fake(
        summaries: Vec<(String, String)>,
        form_response: FormResponse,
        adds_on_form: Option<(String, String)>,
    ) -> Arc<dyn ToolHost> {
        Arc::new(FakeHost {
            summaries: StdMutex::new(summaries),
            permission_error: None,
            form_response,
            adds_on_form,
        })
    }

    #[tokio::test]
    async fn already_set_short_circuits_without_form() {
        let host = fake(
            vec![("MY_KEY".to_string(), "project".to_string())],
            FormResponse::Cancelled { message: None },
            None,
        );
        let out = EnvSecretTool
            .execute(json!({ "name": "MY_KEY" }), ctx(host))
            .await
            .unwrap();
        assert_eq!(out.output.unwrap()["status"], "already_set");
        let oc_schema::types::ToolContent::Text { text } = &out.content[0] else {
            panic!("expected text content");
        };
        assert!(text.contains("already set (project scope)"));
    }

    #[tokio::test]
    async fn set_flow_verifies_persisted_secret() {
        let mut answer = serde_json::Map::new();
        answer.insert("status".to_string(), json!("saved"));
        let host = fake(
            vec![],
            FormResponse::Answered(answer),
            Some(("MY_KEY".to_string(), "global".to_string())),
        );
        let out = EnvSecretTool
            .execute(json!({ "name": "MY_KEY" }), ctx(host))
            .await
            .unwrap();
        let output = out.output.unwrap();
        assert_eq!(output["status"], "set");
        assert_eq!(output["scope"], "global");
    }

    #[tokio::test]
    async fn skipped_and_cancelled_and_denied() {
        let mut answer = serde_json::Map::new();
        answer.insert("status".to_string(), json!("skipped"));
        let host = fake(vec![], FormResponse::Answered(answer), None);
        let err = EnvSecretTool
            .execute(json!({ "name": "MY_KEY" }), ctx(host))
            .await
            .unwrap_err();
        assert!(err.message.contains("chose not to provide"));
        assert_eq!(
            err.metadata.as_ref().unwrap().get("skipped"),
            Some(&json!(true))
        );

        let host = fake(vec![], FormResponse::Cancelled { message: None }, None);
        let err = EnvSecretTool
            .execute(json!({ "name": "MY_KEY" }), ctx(host))
            .await
            .unwrap_err();
        assert!(err.message.contains("was cancelled"));
        assert_eq!(
            err.metadata.as_ref().unwrap().get("cancelled"),
            Some(&json!(true))
        );

        let denied: Arc<dyn ToolHost> = Arc::new(FakeHost {
            summaries: StdMutex::new(vec![]),
            permission_error: Some(PermissionError::Declined),
            form_response: FormResponse::Cancelled { message: None },
            adds_on_form: None,
        });
        let err = EnvSecretTool
            .execute(json!({ "name": "MY_KEY" }), ctx(denied))
            .await
            .unwrap_err();
        assert_eq!(err.message, "Permission denied: request_secret");
    }
}

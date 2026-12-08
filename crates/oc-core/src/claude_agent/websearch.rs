//! Claude Agent's opt-in WebSearch provider.

use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::ClaudeAgent;
use super::process::SystemPrompt;
use super::sessions::Request;

pub struct Provider {
    owner: Weak<ClaudeAgent>,
    key: String,
}

impl Provider {
    pub fn new(owner: Weak<ClaudeAgent>, key: impl Into<String>) -> Self {
        Self {
            owner,
            key: key.into(),
        }
    }
}

#[async_trait]
impl oc_tools::websearch::SearchProvider for Provider {
    fn info(&self) -> oc_tools::websearch::ProviderInfo {
        oc_tools::websearch::ProviderInfo {
            id: "claude-agent".into(),
            name: "Claude Agent".into(),
        }
    }

    async fn execute(
        &self,
        query: &str,
    ) -> Result<Vec<oc_tools::websearch::SearchResult>, oc_tools::websearch::ProviderError> {
        let owner = self.owner.upgrade().ok_or_else(|| {
            oc_tools::websearch::ProviderError::new("Claude Agent is unavailable")
        })?;
        owner
            .search(&self.key, query)
            .await
            .map_err(oc_tools::websearch::ProviderError::new)
    }
}

pub async fn search(
    owner: &Arc<ClaudeAgent>,
    key: &str,
    query: &str,
) -> Result<Vec<oc_tools::websearch::SearchResult>, String> {
    let mut ctx = owner
        .context(key)
        .ok_or_else(|| "Claude Agent is unavailable at this location".to_string())?;
    ctx.directory = std::env::temp_dir().to_string_lossy().into_owned();
    if ctx.io.which().is_none() {
        return Err("Install Claude Code and run `claude auth login` first".into());
    }
    let messages = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let sink = messages.clone();
    let mut connection = owner.connection(key);
    let process_env = ctx.io.env();
    let default_folder = process_env
        .get("HOME")
        .or_else(|| process_env.get("USERPROFILE"))
        .map(|home| {
            std::path::PathBuf::from(home)
                .join(".claude")
                .to_string_lossy()
                .into_owned()
        });
    if default_folder.as_deref().is_some_and(|dir| {
        connection
            .iter()
            .any(|(name, value)| name == "CLAUDE_CONFIG_DIR" && value == dir)
    }) && !process_env.contains_key("CLAUDE_CONFIG_DIR")
    {
        connection.retain(|(name, _)| name != "CLAUDE_CONFIG_DIR");
    }
    let request = Request {
        session_id: None,
        source_id: None,
        model: "haiku".into(),
        effort: None,
        max_output_tokens: None,
        connection,
        system: SystemPrompt::Text(
            "You are a web search relay. Call the WebSearch tool exactly once with the user's message as the query, verbatim. Do not answer from memory and do not call any other tool.".into(),
        ),
        prompt: vec![json!({"role":"user","content":[{"type":"text","text":query}]})],
        tools: vec![],
        native_tools: vec!["WebSearch".into()],
        max_turns: Some(2),
        thinking_disabled: true,
        emit: Arc::new(parking_lot::Mutex::new(Box::new(move |message| sink.lock().push(message.clone())))),
    };
    let cancel = CancellationToken::new();
    let owner = owner.clone();
    let key = key.to_string();
    let run_cancel = cancel.clone();
    let mut task = tokio::spawn(async move { owner.run(&key, &ctx, request, run_cancel).await });
    match tokio::time::timeout(Duration::from_secs(60), &mut task).await {
        Err(_) => {
            cancel.cancel();
            let _ = task.await;
            return Err("Claude did not finish the web search within a minute".into());
        }
        Ok(Err(error)) => return Err(format!("Claude web search task failed: {error}")),
        Ok(Ok(Err(error))) => return Err(error),
        Ok(Ok(Ok(()))) => {}
    }
    let messages = messages.lock().clone();
    extract(&messages).ok_or_else(|| "Claude finished without searching the web".into())
}

pub fn extract(messages: &[Value]) -> Option<Vec<oc_tools::websearch::SearchResult>> {
    let output = messages
        .iter()
        .find(|message| {
            message.get("type").and_then(Value::as_str) == Some("user")
                && message.get("tool_use_result").is_some()
        })?
        .get("tool_use_result")?;
    let items = output.get("results")?.as_array()?;
    let mut results: Vec<oc_tools::websearch::SearchResult> = items
        .iter()
        .flat_map(|item| {
            item.get("content")
                .and_then(Value::as_array)
                .map(|content| {
                    content
                        .iter()
                        .filter_map(|link| {
                            let url = link.get("url")?.as_str()?;
                            let title = link
                                .get("title")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            Some(oc_tools::websearch::SearchResult {
                                url: url.to_string(),
                                title,
                                content: None,
                                published: None,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect();
    let summary = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !summary.is_empty()
        && let Some(first) = results.first_mut()
    {
        let title = first.title.take().unwrap_or_default();
        first.title = Some(format!(
            "Summary of all results below, written by Claude (top source: {title})"
        ));
        first.content = Some(summary);
    }
    Some(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_websearch_result_links_and_summary() {
        let messages = [
            json!({"type":"user","tool_use_result":{"results":["A summary.",{"content":[{"title":"Rust","url":"https://rust-lang.org"}]}]}}),
        ];
        let results = extract(&messages).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].url, "https://rust-lang.org");
        assert_eq!(
            results[0].title.as_deref(),
            Some("Summary of all results below, written by Claude (top source: Rust)")
        );
        assert_eq!(results[0].content.as_deref(), Some("A summary."));
    }

    #[test]
    fn native_search_uses_only_the_websearch_tool_with_two_turns() {
        let options = super::super::process::Options {
            executable: "claude".into(),
            bun: None,
            cwd: None,
            env: Default::default(),
            model: Some("haiku".into()),
            effort: None,
            resume: None,
            session_id: None,
            include_partial_messages: false,
            persist: false,
            native_tools: vec!["WebSearch".into()],
            max_turns: Some(2),
            thinking_disabled: true,
            system: SystemPrompt::Default,
            hooks: None,
            tools: None,
        };
        let args = super::super::process::args(&options);
        assert!(args.iter().any(|arg| arg == "--tools=WebSearch"));
        assert!(args.iter().any(|arg| arg == "--allowedTools=WebSearch"));
        assert!(args.iter().any(|arg| arg == "--max-turns=2"));
        assert!(args.iter().any(|arg| arg == "--thinking=disabled"));
        assert!(!args.iter().any(|arg| arg == "--thinking=adaptive"));
    }
}

//! Account-folder selection and rate-limit retry (`ClaudeAccounts`).

use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::sessions::{Context, Request};
use super::{ClaudeAgent, stream};

const LAST: &str = "last-account";

fn start_index(
    dirs: &[String],
    own: Option<&str>,
    parent: Option<&str>,
    last: Option<&str>,
) -> usize {
    own.or(parent)
        .or(last)
        .and_then(|dir| dirs.iter().position(|candidate| candidate == dir))
        .unwrap_or(0)
}

fn rotate_dirs(
    mut dirs: Vec<String>,
    own: Option<&str>,
    parent: Option<&str>,
    last: Option<&str>,
) -> Vec<String> {
    let start = start_index(&dirs, own, parent, last);
    dirs.rotate_left(start);
    dirs
}

struct Emission {
    visible: bool,
    messages: Vec<Value>,
    failure: stream::Failure,
    limit_failed: bool,
}

/// Runs a Claude request in the selected config folder and retries the next folder only when Claude rejects the
/// request for a plan limit before any assistant output was shown.
pub async fn run(
    owner: &Arc<ClaudeAgent>,
    key: &str,
    ctx: &Context,
    request: Request,
    cancel: CancellationToken,
) -> Result<(), String> {
    let dirs = owner.config_dirs(key);
    let has_api_credentials = request
        .connection
        .iter()
        .any(|(name, _)| matches!(name.as_str(), "ANTHROPIC_API_KEY" | "ANTHROPIC_AUTH_TOKEN"));
    if dirs.len() < 2 || has_api_credentials {
        return owner.registry.run(ctx, request, cancel).await;
    }

    let storage = &ctx.storage;
    let own = if let Some(id) = request.session_id.as_deref() {
        storage
            .get(&format!("accounts/{id}"))
            .await
            .and_then(|v| v.as_str().map(str::to_string))
    } else {
        None
    };
    let parent = if own.is_none() {
        if let Some(id) = request.source_id.as_deref() {
            storage
                .get(&format!("accounts/{id}"))
                .await
                .and_then(|v| v.as_str().map(str::to_string))
        } else {
            None
        }
    } else {
        None
    };
    let last = storage
        .get(LAST)
        .await
        .and_then(|v| v.as_str().map(str::to_string));
    let dirs = rotate_dirs(dirs, own.as_deref(), parent.as_deref(), last.as_deref());

    let downstream = request.emit.clone();
    for (index, dir) in dirs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(super::sessions::CANCELLED.into());
        }
        let mut attempt = request.clone();
        attempt
            .connection
            .retain(|(name, _)| name != "CLAUDE_CONFIG_DIR");
        let process_env = ctx.io.env();
        let home = process_env
            .get("HOME")
            .or_else(|| process_env.get("USERPROFILE"));
        let default_dir = home.map(|home| {
            PathBuf::from(home)
                .join(".claude")
                .to_string_lossy()
                .into_owned()
        });
        if default_dir.as_deref() != Some(dir.as_str())
            || process_env.contains_key("CLAUDE_CONFIG_DIR")
        {
            attempt
                .connection
                .push(("CLAUDE_CONFIG_DIR".into(), dir.clone()));
        }

        let emission = Arc::new(Mutex::new(Emission {
            visible: false,
            messages: Vec::new(),
            failure: stream::Failure::default(),
            limit_failed: false,
        }));
        let state = emission.clone();
        let visible_state = emission.clone();
        let output = downstream.clone();
        attempt.emit = Arc::new(parking_lot::Mutex::new(Box::new(move |message| {
            let flush = {
                let mut state = state.lock();
                if state.failure.check(message).is_some() && state.failure.is_limited() {
                    state.limit_failed = true;
                }
                if state.visible {
                    None
                } else {
                    state.messages.push(message.clone());
                    let visible = message.get("type").and_then(Value::as_str)
                        == Some("stream_event")
                        || (message.get("type").and_then(Value::as_str) == Some("assistant")
                            && !message.get("error").is_some_and(oc_ai::json::truthy));
                    if visible {
                        state.visible = true;
                        Some(std::mem::take(&mut state.messages))
                    } else {
                        None
                    }
                }
            };
            if let Some(messages) = flush {
                for message in messages {
                    let mut output = output.lock();
                    output(&message);
                }
            } else if visible_state.lock().visible {
                let mut output = output.lock();
                output(message);
            }
        })));

        let result = owner.registry.run(ctx, attempt, cancel.clone()).await;
        let (visible, buffered, limit_failed) = {
            let mut state = emission.lock();
            (
                state.visible,
                std::mem::take(&mut state.messages),
                state.limit_failed,
            )
        };
        let retry = result.is_ok() && !visible && index + 1 < dirs.len() && limit_failed;
        if retry {
            tracing::info!(from = %dir, to = %dirs[index + 1], "Claude Agent plan limit; retrying with the next config folder");
            continue;
        }
        if !visible {
            for message in buffered {
                let mut downstream = downstream.lock();
                downstream(&message);
            }
        }
        result?;
        if !limit_failed {
            if let Some(session_id) = request.session_id.as_deref() {
                storage
                    .set(&format!("accounts/{session_id}"), json!(dir))
                    .await;
            }
            storage.set(LAST, json!(dir)).await;
        }
        return Ok(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_selection_prefers_session_then_parent_then_last_and_wraps() {
        let dirs = vec!["/a".into(), "/b".into(), "/c".into()];
        assert_eq!(
            rotate_dirs(dirs.clone(), Some("/b"), Some("/c"), Some("/a")),
            vec!["/b", "/c", "/a"]
        );
        assert_eq!(
            rotate_dirs(dirs.clone(), None, Some("/c"), Some("/b")),
            vec!["/c", "/a", "/b"]
        );
        assert_eq!(
            rotate_dirs(dirs.clone(), None, None, Some("/b")),
            vec!["/b", "/c", "/a"]
        );
        assert_eq!(
            rotate_dirs(dirs, None, None, Some("/missing")),
            vec!["/a", "/b", "/c"]
        );
    }
}

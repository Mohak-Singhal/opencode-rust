//! Session title generation (`core/session/title.ts`, `context.selectTitle`).

use std::sync::Arc;

use futures::StreamExt;
use oc_ai::types::{Message as LlmMessage, SystemPart};
use oc_ai::{LLMEvent, LLMRequest};
use oc_schema::Message;
use oc_schema::event::SessionEvent;
use oc_schema::types::{SessionInfo, TokenUsage};
use tokio_util::sync::CancellationToken;

use crate::runner::Engine;

const MAX_LENGTH: usize = 100;
const MAX_CONTEXT_LENGTH: usize = 8_000;
const MAX_FIRST_MESSAGE_LENGTH: usize = 2_000;

/// A generated title of at most 100 UTF-16 code units; the cut never splits a character (2.3.1, #63967).
pub fn truncate(v: &str) -> String {
    if v.encode_utf16().count() <= MAX_LENGTH {
        return v.to_string();
    }
    format!("{}...", oc_tools::util::js::utf16_prefix(v, MAX_LENGTH - 3))
}

/// `isExactRootFallback`: no title, or exactly `New session - {ISO(created)}`.
pub fn is_untitled(s: &SessionInfo) -> bool {
    match &s.title {
        None => true,
        Some(t) => {
            let iso = chrono::DateTime::from_timestamp_millis(s.time.created as i64)
                .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
                .unwrap_or_default();
            *t == format!("New session - {iso}")
        }
    }
}

/// What reading a title stream produced.
#[derive(Default)]
struct TitleRun {
    chunks: Vec<(String, String)>,
    commentary: std::collections::HashSet<String>,
    failed: bool,
    tokens: TokenUsage,
    cost: f64,
    any_usage: bool,
}

impl Engine {
    async fn title_attempt(
        &self,
        session: &SessionInfo,
        key: &str,
        system: Option<&str>,
        agent_model: bool,
        text: &str,
        model: &oc_ai::catalog::ResolvedModel,
    ) -> Option<String> {
        let mut req = LLMRequest::new(model.language_model.clone());
        if let Some(s) = system {
            req.system = vec![SystemPart::text(s)];
        }
        req.messages = vec![LlmMessage::user_text(text)];
        self.session_http(session, &mut req);
        req.cache = crate::runner::request_cache(model);
        // The built-in Copilot `session.title` hook runs first: the account's free utility model.
        let preset = if model.model.provider_id == oc_ai::catalog::copilot::PROVIDER_ID
            && self.app.plugins.copilot_enabled(key)
        {
            self.app
                .plugins
                .copilot
                .utility_title(
                    key,
                    &session.id,
                    agent_model,
                    &req.system,
                    &req.messages,
                    None,
                )
                .await
        } else {
            None
        };
        // `session.title` may shape the request or answer it (`result`, used verbatim).
        let shaped = crate::plugin_request::shape(
            &self.app.plugins,
            &session.location.directory,
            crate::plugin_request::Kind::Title,
            &session.id,
            "title",
            &model.model_ref(),
            &mut req,
            preset,
            None,
        )
        .await;
        let http = match shaped {
            Ok(shaped) if shaped.result.is_some() => return shaped.result,
            Ok(shaped) => shaped.http,
            Err(error) => {
                tracing::warn!(%error, "session.title hook failed");
                return None;
            }
        };
        let metadata_key = req.metadata_key();
        let costs: Vec<crate::usage::Cost> = model
            .cost()
            .iter()
            .map(|c| crate::usage::Cost {
                tier_size: c.tier.as_ref().map(|t| t.size.max(0) as u64),
                input: c.input,
                output: c.output,
                cache_read: c.cache.read,
                cache_write: c.cache.write,
            })
            .collect();
        let run = self
            .read_title_stream(req, http, &metadata_key, &costs)
            .await;
        if run.any_usage {
            let _ = self.app.bus.commit_one(SessionEvent::UsageRecorded {
                session_id: session.id.clone(),
                source: "title".into(),
                cost: run.cost,
                tokens: run.tokens,
            });
        }
        if run.failed {
            return None;
        }
        let out: String = run
            .chunks
            .into_iter()
            .filter(|(id, _)| !run.commentary.contains(id))
            .map(|(_, text)| text)
            .collect();
        out.split('\n')
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    }

    /// Streams the title request and gathers its text chunks, commentary blocks and usage.
    async fn read_title_stream(
        &self,
        req: LLMRequest,
        http: Option<Arc<dyn oc_ai::route::transport::HttpHook>>,
        metadata_key: &str,
        costs: &[crate::usage::Cost],
    ) -> TitleRun {
        let mut run = TitleRun::default();
        match self
            .client
            .stream_with(req, CancellationToken::new(), http)
            .await
        {
            Err(_) => run.failed = true,
            Ok(mut stream) => {
                while let Some(ev) = stream.next().await {
                    match ev {
                        Err(_) => {
                            run.failed = true;
                            break;
                        }
                        Ok(LLMEvent::ProviderError { .. }) => run.failed = true,
                        // Responses can classify a text block only when it ends; filter after the stream completes.
                        Ok(
                            LLMEvent::TextStart {
                                id,
                                provider_metadata,
                            }
                            | LLMEvent::TextEnd {
                                id,
                                provider_metadata,
                                ..
                            },
                        ) => {
                            phase(
                                &mut run.commentary,
                                &id,
                                provider_metadata.as_ref(),
                                metadata_key,
                            );
                        }
                        Ok(LLMEvent::TextDelta {
                            id,
                            text,
                            provider_metadata,
                        }) => {
                            phase(
                                &mut run.commentary,
                                &id,
                                provider_metadata.as_ref(),
                                metadata_key,
                            );
                            run.chunks.push((id, text));
                        }
                        Ok(LLMEvent::StepFinish { usage, .. }) => {
                            let (c, t) = crate::usage::record(usage.as_ref(), costs);
                            run.cost += c;
                            run.tokens.add(&t);
                            run.any_usage = true;
                        }
                        Ok(_) => {}
                    }
                }
            }
        }
        run
    }

    pub async fn generate_title(self: &Arc<Self>, session_id: &str) -> anyhow::Result<()> {
        let Ok(session) = self.app.sessions.get(session_id) else {
            return Ok(());
        };
        let msgs = self.app.db.session_messages(session_id)?;
        let Some((first_id, first)) = msgs.iter().find_map(|(_, m)| match m {
            Message::User { id, text, .. } => Some((id.clone(), text.clone())),
            _ => None,
        }) else {
            return Ok(());
        };
        // An already titled session is renamed from the conversation so far.
        let text = if is_untitled(&session) {
            message_prompt(&first)
        } else {
            match crate::session::history::load(
                &self.app.db,
                session_id,
                crate::session::history::Boundary::Latest,
            ) {
                Ok(messages) => conversation_text(&first_id, &first, &messages),
                Err(_) => message_prompt(&first),
            }
        };
        // `context.selectTitle` reads only the title agent and the models, not the step's full context
        // (`context.select`: tools, MCP, skills, instructions), so the title request is not held behind that work.
        let location = self.location(&session.location.directory).await?;
        let agents = self
            .app
            .plugins
            .agents(&location, &self.app.global.home)
            .await;
        let Some(agent) = agents.items.get("title").cloned() else {
            return Ok(());
        };
        let catalog = self
            .models
            .catalog_at(&location.entries, Some(&location.key))
            .await?;
        let config_model =
            oc_config::fold::model(&location.entries).map(|m| oc_schema::types::ModelRef {
                id: m.model.clone(),
                provider_id: m.provider_id.clone(),
                variant: m.variant.clone(),
            });
        let session_model = session.model.clone().or_else(|| {
            agents
                .select(session.agent.as_deref())
                .and_then(|a| crate::runner::agent_model(&catalog, a))
        });
        let primary = self
            .models
            .resolve_for_session(
                Some(&location.key),
                &catalog,
                session_id,
                session_model.as_ref(),
                config_model.as_ref(),
                crate::plugin_request::Kind::Title,
                &agent.id,
            )
            .await
            .ok();
        // The title model at its lowest reasoning variant: the agent's model, the provider's small model, or the
        // primary model when it has a variant below the one the session selected.
        let candidate: Option<(String, String, Option<String>)> = match (&agent.model, &primary) {
            (Some(m), _) => catalog.model(&m.provider_id, &m.id).map(|info| {
                (
                    info.provider_id.clone(),
                    info.id.clone(),
                    m.variant.clone().or_else(|| minimal_variant(info)),
                )
            }),
            (None, Some(p)) => match catalog.small_model(&p.model.provider_id) {
                Some(small) => Some((
                    small.provider_id.clone(),
                    small.id.clone(),
                    minimal_variant(small),
                )),
                None => catalog
                    .model(&p.model.provider_id, &p.model.id)
                    .and_then(|info| {
                        lower_variant(info, p.variant.as_deref())
                            .map(|v| (info.provider_id.clone(), info.id.clone(), Some(v)))
                    }),
            },
            _ => None,
        };
        let preferred = match candidate {
            Some((provider, id, variant)) => {
                let candidate = oc_schema::types::ModelRef {
                    id,
                    provider_id: provider,
                    variant,
                };
                self.models
                    .resolve_selected(
                        Some(&location.key),
                        &catalog,
                        session_id,
                        &candidate,
                        crate::plugin_request::Kind::Title,
                        &agent.id,
                    )
                    .await
                    .ok()
            }
            None => None,
        };
        let Some(selected) = preferred.clone().or(primary.clone()) else {
            return Ok(());
        };
        let agent_model = agent.model.is_some();
        let mut title = self
            .title_attempt(
                &session,
                &location.key,
                agent.system.as_deref(),
                agent_model,
                &text,
                &selected,
            )
            .await;
        if title.is_none()
            && let (Some(p), true) = (&primary, preferred.is_some())
            && p.model_ref() != selected.model_ref()
        {
            title = self
                .title_attempt(
                    &session,
                    &location.key,
                    agent.system.as_deref(),
                    agent_model,
                    &text,
                    p,
                )
                .await;
        }
        let Some(title) = title.filter(|t| !t.is_empty()) else {
            return Ok(());
        };
        let title = truncate(&title);
        let current = self.app.sessions.get(session_id)?;
        if current.title != session.title || current.title.as_deref() == Some(title.as_str()) {
            return Ok(());
        }
        self.app.sessions.rename(session_id, &title)?;
        Ok(())
    }
}

/// Tracks the text blocks a Responses model marked as commentary (`phase`), which a title leaves out.
fn phase(
    commentary: &mut std::collections::HashSet<String>,
    id: &str,
    metadata: Option<&oc_ai::ProviderMetadata>,
    key: &str,
) {
    match metadata
        .and_then(|m| m.get(key))
        .and_then(|m| m.get("phase"))
    {
        Some(serde_json::Value::String(p)) if p == "commentary" => {
            commentary.insert(id.to_string());
        }
        Some(serde_json::Value::String(p)) if p == "final_answer" => {
            commentary.remove(id);
        }
        Some(serde_json::Value::Null) => {
            commentary.remove(id);
        }
        _ => {}
    }
}

/// Variant IDs that minimize reasoning output, in preference order.
const MINIMAL_REASONING_VARIANTS: [&str; 3] = ["none", "minimal", "low"];

fn variant_ids(info: &oc_ai::catalog::types::ModelInfo) -> Vec<&str> {
    info.variants.iter().map(|x| x.id.as_str()).collect()
}

fn minimal_variant(info: &oc_ai::catalog::types::ModelInfo) -> Option<String> {
    minimal_of(&variant_ids(info))
}

fn lower_variant(
    info: &oc_ai::catalog::types::ModelInfo,
    selected: Option<&str>,
) -> Option<String> {
    lower_of(&variant_ids(info), selected)
}

/// `minimalVariant`
pub fn minimal_of(variants: &[&str]) -> Option<String> {
    MINIMAL_REASONING_VARIANTS
        .into_iter()
        .find(|v| variants.contains(v))
        .map(String::from)
}

/// `lowerVariant`: `none` and `minimal` always reduce reasoning. `low` can enable reasoning on a model whose
/// default does not reason, so it is only used when it ranks below the variant the session selected.
pub fn lower_of(variants: &[&str], selected: Option<&str>) -> Option<String> {
    let rank = |id: Option<&str>| -> i64 {
        id.and_then(|id| variants.iter().position(|x| *x == id))
            .map(|i| i as i64)
            .unwrap_or(-1)
    };
    MINIMAL_REASONING_VARIANTS
        .into_iter()
        .find(|v| rank(Some(v)) != -1 && (*v != "low" || rank(Some(v)) < rank(selected)))
        .map(String::from)
}

// Framing the input as text to name keeps models from answering or carrying out the request instead.
pub fn message_prompt(text: &str) -> String {
    format!(
        "Here is the first message of the conversation:\n\n<message>\n{text}\n</message>\n\nReply with only the title."
    )
}

pub fn conversation_prompt(text: &str) -> String {
    format!(
        "Here is the conversation so far:\n\n<conversation>\n{text}\n</conversation>\n\nReply with only the title."
    )
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `TextBoundary.head`: the first `n` UTF-16 code units, without half a character.
fn js_head(s: &str, n: usize) -> String {
    oc_tools::util::js::utf16_prefix(s, n).to_string()
}

/// `TextBoundary.tail`: the last `n` UTF-16 code units, without half a character.
fn js_tail(s: &str, n: usize) -> String {
    oc_tools::util::js::utf16_suffix(s, n).to_string()
}

/// The re-title input for an already titled session: the original request and the newest conversation that fits.
pub fn conversation_text(first_id: &str, first: &str, messages: &[Message]) -> String {
    let js_trim = oc_tools::util::js::trim;
    let original = format!(
        "Original request:\n{}",
        js_head(first, MAX_FIRST_MESSAGE_LENGTH)
    );
    let recent = messages
        .iter()
        .filter_map(|m| match m {
            Message::User { id, text, .. } if id != first_id => {
                Some(format!("User: {}", js_trim(text)))
            }
            Message::Assistant(a) => {
                let text = a
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        oc_schema::message::AssistantContent::Text { text, .. } => {
                            Some(js_trim(text))
                        }
                        _ => None,
                    })
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                (!text.is_empty()).then(|| format!("Assistant: {text}"))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    if recent.is_empty() {
        return conversation_prompt(&original);
    }
    let prefix = format!("{original}\n\nRecent conversation:\n");
    let budget = MAX_CONTEXT_LENGTH as i64
        - utf16_len(&conversation_prompt("")) as i64
        - utf16_len(&prefix) as i64;
    // `slice(-budget)`: a budget of zero or less keeps everything (or drops the first characters), never reached
    // with a first message cut to 2,000 characters.
    let tail = if budget > 0 {
        js_tail(&recent, budget as usize)
    } else {
        recent
    };
    conversation_prompt(&format!("{prefix}{tail}"))
}

#[cfg(test)]
mod tests;

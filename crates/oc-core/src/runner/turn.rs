//! One model step: the tool runner and `run_step`.

use std::collections::HashMap;
use std::sync::Arc;

use oc_schema::event::SessionEvent;
use oc_schema::types::SessionError;
use oc_tools::tool::ToolConfig;
use tokio_util::sync::CancellationToken;

use super::{
    CONTINUE_AFTER_OUTPUT_LIMIT, Engine, Loaded, flag_enabled_full_and_repl, full_codemode,
};
use crate::coordinator::DrainError;
use crate::retry::Policy;
use crate::runner::check::LocalTools;
use crate::step;
use crate::step::{Outcome, StepError, ToolRunner};

impl Engine {
    pub(super) fn tool_runner(
        self: &Arc<Self>,
        loaded: &Loaded,
        assistant: &str,
        renamed: Option<HashMap<String, String>>,
    ) -> Arc<dyn ToolRunner> {
        let entries = &loaded.sel.location.entries;
        // The location's web search registry with its config selection (`opencode.config.websearch`).
        if let Some(selection) = crate::plugins::config_websearch_selection(entries)
            && let Some(websearch) = self.app.plugins.websearch_for(&loaded.sel.location.key)
        {
            websearch.set_config_selection(Some(selection));
        }
        let tool_output = oc_config::fold::tool_output(entries);
        let config = ToolConfig {
            tool_output_max_lines: tool_output.and_then(|t| t.max_lines).map(|v| v as usize),
            tool_output_max_bytes: tool_output.and_then(|t| t.max_bytes).map(|v| v as usize),
            subagent_depth: Some(oc_config::fold::subagent_depth(entries)),
            shell: oc_config::fold::shell(entries).map(str::to_string),
            instructions_claude: oc_config::discovery::instructions_claude(),
            codemode_agents: oc_config::flag::enabled(entries, "codemode_agents"),
            codemode_repl: oc_config::flag::enabled(entries, "codemode_repl"),
            image_model: match oc_config::fold::image_generate(entries) {
                Some(oc_config::schema::ImageGenerate::Settings { model: Some(m) }) => {
                    Some(oc_tools::tools::image_generate::ConfiguredModel {
                        provider_id: m.provider_id.clone(),
                        model: m.model.clone(),
                        variant: m.variant.clone(),
                    })
                }
                _ => None,
            },
            video_model: match oc_config::fold::video_generate(entries) {
                Some(oc_config::schema::VideoGenerate::Settings { model: Some(m) }) => {
                    Some(oc_tools::tools::image_generate::ConfiguredModel {
                        provider_id: m.provider_id.clone(),
                        model: m.model.clone(),
                        variant: m.variant.clone(),
                    })
                }
                _ => None,
            },
            ..Default::default()
        };
        // The tools advertised in this request: a call to a known tool that was not offered (e.g. `patch`
        // for models that edit with `edit`/`write`) fails with "Tool is not available for this request"
        // (core/src/tool.ts Snapshot.execute `input.definitions`).
        let ctx = self.definition_context(loaded);
        let advertised: HashMap<String, String> = renamed.unwrap_or_else(|| {
            loaded
                .sel
                .snapshot
                .definitions(
                    &ctx,
                    crate::codemode::execute_definition_for(
                        &loaded.sel.snapshot,
                        full_codemode(&loaded.sel.location.entries),
                        flag_enabled_full_and_repl(&loaded.sel.location.entries),
                    ),
                )
                .into_iter()
                .map(|d| (d.name.clone(), d.name))
                .collect()
        });
        Arc::new(LocalTools {
            key: loaded.sel.location.key.clone(),
            engine: self.clone(),
            advertised,
            snapshot: loaded.sel.snapshot.clone(),
            config: Arc::new(config),
            session: loaded.sel.session.clone(),
            agent: loaded.sel.agent.id.clone(),
            message_id: assistant.into(),
            project: loaded.sel.location.project.clone(),
            mcp: loaded.sel.mcp.clone(),
            mcp_skill_entries: loaded.sel.mcp_skill_entries.clone(),
            full_codemode: full_codemode(entries),
            opencode_api_enabled: oc_config::flag::enabled(
                &loaded.sel.location.entries,
                "opencode_api",
            ),
            skills: Arc::new(
                loaded
                    .sel
                    .skills
                    .iter()
                    .map(|s| oc_tools::host::SkillInfo {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        description: s.description.clone(),
                        path: s.path.clone(),
                        content: s.content.clone(),
                        files: s.files.clone(),
                    })
                    .collect(),
            ),
        })
    }

    /// `runStep`
    pub(super) async fn run_step(
        self: &Arc<Self>,
        first: Loaded,
        step: u32,
        cancel: CancellationToken,
    ) -> Result<bool, DrainError> {
        let session_id = first.sel.session.id.clone();
        let mut assistant = oc_schema::id::message();
        let mut retry = Policy::default();
        let mut initial = Some(first);
        let mut recover_continuation = true;
        let mut recover_overflow = true;
        let mut recover_signature = true;
        // `MAX_MEDIA_RECOVERIES` (v2.4.6 llm.ts:47).
        let mut media_recoveries: u32 = 4;
        let mut retry_attempt: Option<u32> = None;
        loop {
            let loaded = match initial.take() {
                Some(l) => l,
                None => {
                    let sel = self.prepare_context(&session_id).await?;
                    self.load(sel).await?
                }
            };
            match self
                .compact(&loaded, crate::compaction::Trigger::Auto, cancel.clone())
                .await
            {
                Ok(crate::compaction::CompactOutcome::Failed(e)) => {
                    return Err(DrainError::Failed(crate::errors::StepFailed(e).into()));
                }
                Ok(crate::compaction::CompactOutcome::Completed) => {
                    crate::media_limit::MEDIA_LIMITS.clear_session(&session_id);
                    assistant = oc_schema::id::message();
                    continue;
                }
                Ok(crate::compaction::CompactOutcome::Skipped) => {}
                Err(e) if e.downcast_ref::<crate::compaction::Interrupted>().is_some() => {
                    return Err(DrainError::Interrupted);
                }
                Err(e) => return Err(DrainError::Failed(e)),
            }
            self.precompute(&loaded, false)
                .await
                .map_err(DrainError::Failed)?;
            let step_limit = loaded.sel.agent.steps.is_some_and(|s| step >= s);
            let (mut request, _) = self.request(&loaded, step_limit);
            let empty_signature =
                crate::thinking_signature::ThinkingSignature::sends_empty_signature(&request);
            // The route this attempt asks, kept for a signature refusal (`recoverSignature`).
            let attempt_request = request.clone();
            let shaped = self
                .shape_primary(&loaded, &mut request)
                .await
                .map_err(DrainError::Failed)?;
            // Upstream model-request.ts applies these transformations after the
            // context/model-request hooks, so plugin-generated parts are handled too.
            // Preserve the upstream order: unsupportedParts, then boundImages.
            let rules = crate::unsupported_media::MediaRules {
                input: &loaded.resolved.capabilities().input,
                provider: &loaded.resolved.model.provider_id,
                protocol: Some(request.model.route.protocol.id()),
            };
            crate::unsupported_media::unsupported_parts(&mut request.messages, &rules);
            // v2.4.6 `boundMedia(..., mediaLimits.bounds(session, model))`: default image and audio/video budgets
            // plus what earlier media-limit / payload-too-large rejections taught this (session, route).
            let media_route = {
                let model = loaded.resolved.model_ref();
                crate::media_limit::route_key(
                    &model.provider_id,
                    &model.id,
                    &attempt_request.base_url(),
                )
            };
            crate::media_limit::bound_media(
                &mut request.messages,
                crate::media_limit::MEDIA_LIMITS
                    .bounds(&session_id, &media_route)
                    .as_ref(),
            );
            let sent_media = crate::media_limit::measure_media(&request.messages);
            let key = loaded.sel.location.key.clone();
            // `webSocket: "session"` + `model.transport === "websocket"` (model-request.ts): the session's socket
            // carries the step when the route offers one; HTTP hooks still wrap any HTTP fallback.
            let web_socket =
                (loaded.resolved.transport.as_deref() == Some("websocket")).then(|| {
                    let interceptor = crate::plugin_request::ws_hooks(
                        &self.app.plugins,
                        &key,
                        crate::plugin_request::Kind::Primary,
                        &session_id,
                        &loaded.sel.agent.id,
                        &loaded.resolved.model_ref(),
                    );
                    let idle = crate::model_transport::IdleTimeout::from_chunk_timeout(
                        loaded.resolved.chunk_timeout,
                    );
                    self.app
                        .model_transport
                        .bind(&session_id, interceptor, idle)
                });
            let retry_hook: Option<step::RetryHook> = crate::plugin_request::has_retry_hook(
                &self.app.plugins,
                &key,
                &loaded.resolved.model.provider_id,
            )
            .then(|| {
                let plugins = self.app.plugins.clone();
                let (session, agent, model) = (
                    session_id.clone(),
                    loaded.sel.agent.id.clone(),
                    loaded.resolved.model_ref(),
                );
                let hook: step::RetryHook = Arc::new(move |error, attempt, decision| {
                    let (plugins, key, session, agent, model) = (
                        plugins.clone(),
                        key.clone(),
                        session.clone(),
                        agent.clone(),
                        model.clone(),
                    );
                    Box::pin(async move {
                        crate::plugin_request::retry(
                            &plugins, &key, &session, &agent, &model, &error, attempt, decision,
                        )
                        .await
                    })
                });
                hook
            });
            let cost: Vec<crate::usage::Cost> = loaded
                .resolved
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
            let resolved = &loaded.resolved;
            let key = resolved
                .language_model
                .route
                .provider_metadata_key
                .clone()
                .unwrap_or_else(|| resolved.language_model.provider.clone());
            let outcome = step::attempt(step::Input {
                bus: self.app.bus.clone(),
                client: self.client.clone(),
                session_id: session_id.clone(),
                assistant_message_id: assistant.clone(),
                agent: loaded.sel.agent.id.clone(),
                model: resolved.model_ref(),
                provider_metadata_key: key,
                cost,
                request,
                tool_choice_none: step_limit,
                tools: self.tool_runner(&loaded, &assistant, shaped.tools),
                retry_hook,
                http_hook: shaped.http,
                web_socket,
                snapshots: self.snapshotter(&loaded),
                recover_continuation,
                retry: &mut retry,
                cancel: cancel.clone(),
                location_closed: {
                    let location = loaded.sel.location.clone();
                    Arc::new(move || location.is_closed())
                },
                interruption: {
                    let app = self.app.clone();
                    let key = session_id.clone();
                    Some(Arc::new(move || {
                        app.coordinator.get().and_then(|c| c.interruption(&key))
                    }))
                },
                handoff_prepared: {
                    let shell = self.shell.clone();
                    Some(Arc::new(move || shell.handoff_prepared()))
                },
                retry_attempt,
                recover_overflow: {
                    let this = self.clone();
                    let loaded_ref = &loaded;
                    let cancel = cancel.clone();
                    let enabled = recover_overflow;
                    Box::new(move || {
                        Box::pin(async move {
                            enabled
                                && matches!(
                                    this.compact(
                                        loaded_ref,
                                        crate::compaction::Trigger::Overflow,
                                        cancel
                                    )
                                    .await,
                                    Ok(crate::compaction::CompactOutcome::Completed)
                                )
                        })
                    })
                },
                sends_empty_signature: empty_signature,
                recover_media: {
                    let enabled = media_recoveries > 0;
                    let session = session_id.clone();
                    let route = media_route;
                    let (counts, bytes) = sent_media;
                    Some(Box::new(move |failure: oc_ai::AIError| {
                        Box::pin(async move {
                            if !enabled {
                                return false;
                            }
                            let limits = &crate::media_limit::MEDIA_LIMITS;
                            if failure.classification()
                                == Some(oc_ai::error::FailureClassification::MediaLimit)
                            {
                                let detail =
                                    [Some(failure.message.as_str()), failure.body.as_deref()]
                                        .into_iter()
                                        .flatten()
                                        .filter(|v| !v.is_empty())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                return limits
                                    .record_count_failure(&session, &route, &detail, counts);
                            }
                            limits.record_payload_failure(&session, &route, bytes)
                        })
                    }))
                },
                recover_signature: {
                    let signatures = self.signatures.clone();
                    let enabled = recover_signature;
                    let failed = attempt_request;
                    Box::new(move || {
                        Box::pin(async move {
                            if !enabled {
                                return false;
                            }
                            signatures.reject(&failed);
                            true
                        })
                    })
                },
            })
            .await;
            match outcome {
                Ok(Outcome::Completed { needs_continuation }) => {
                    // The session is about to go idle, which leaves the background summary time to finish.
                    if !needs_continuation {
                        self.precompute(&loaded, true)
                            .await
                            .map_err(DrainError::Failed)?;
                    }
                    return Ok(needs_continuation);
                }
                Ok(Outcome::Retry {
                    error,
                    decision,
                    fresh_assistant,
                }) => {
                    crate::retry::wait(
                        &self.app.bus,
                        &session_id,
                        &assistant,
                        decision,
                        error,
                        &cancel,
                    )
                    .await?;
                    // A failure after output started keeps that message; the retry streams into a new one and history
                    // replays the failed one cut at its last local call that ran (no continuation prompt since 2.3.0).
                    if fresh_assistant {
                        assistant = oc_schema::id::message();
                    }
                    retry_attempt = Some(decision.attempt);
                }
                Ok(Outcome::OutputLimit { needs_continuation }) => {
                    // The current response is included. User input or any other finish breaks the streak.
                    if self
                        .output_limit_exhausted(&session_id)
                        .map_err(DrainError::Failed)?
                    {
                        return Err(DrainError::Failed(
                            crate::errors::StepFailed(SessionError::new(
                                "output-limit",
                                "Response still truncated after two output token limit continuations",
                            ))
                            .into(),
                        ));
                    }
                    if needs_continuation {
                        return Ok(true);
                    }
                    self.app.bus.commit_one(SessionEvent::Synthetic {
                        session_id: session_id.clone(),
                        text: CONTINUE_AFTER_OUTPUT_LIMIT.into(),
                        description: None,
                        metadata: None,
                    })?;
                    assistant = oc_schema::id::message();
                    retry_attempt = None;
                }
                Ok(Outcome::Compacted) => {
                    recover_overflow = false;
                    crate::media_limit::MEDIA_LIMITS.clear_session(&session_id);
                    assistant = oc_schema::id::message();
                    retry_attempt = None;
                }
                Ok(Outcome::TrimMedia) => {
                    media_recoveries = media_recoveries.saturating_sub(1);
                    retry_attempt = None;
                }
                Ok(Outcome::RecoverFull) => {
                    recover_continuation = false;
                    retry_attempt = None;
                }
                Ok(Outcome::RequireSignature) => {
                    // The route now requires signatures, so the next attempt drops the unsigned thinking it refused.
                    recover_signature = false;
                    retry_attempt = None;
                }
                Err(StepError::Interrupted) => return Err(DrainError::Interrupted),
                Err(StepError::Declined) => {
                    // Upstream records `stopReason("user")` when a decline ends
                    // the drain, so settlement is a user interruption (idle
                    // append), not a shutdown.
                    self.app
                        .coordinator()
                        .record_stop_reason(&session_id, crate::coordinator::Reason::User);
                    return Err(DrainError::Interrupted);
                }
                Err(StepError::Failed(f)) => return Err(DrainError::Failed(f.into())),
                Err(StepError::Defect(e)) => return Err(DrainError::Failed(e)),
            }
            if cancel.is_cancelled() {
                return Err(DrainError::Interrupted);
            }
        }
    }
}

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
use crate::step::{Outcome, StepError};

impl Engine {
    pub(crate) async fn resume_codemode_job(
        self: &Arc<Self>,
        session_id: &str,
        message_id: &str,
        job_id: String,
        notification_id: String,
        call_id: String,
        code: String,
    ) -> anyhow::Result<()> {
        let selected = self.select(session_id).await?;
        let loaded = self.load(selected).await?;
        self.tool_runner(&loaded, message_id, None)
            .resume_codemode_job(
                job_id,
                call_id,
                message_id.to_string(),
                code,
                notification_id,
            )
            .await
            .map(|_| ())
            .map_err(|error| anyhow::anyhow!(error.message))
    }

    pub(super) fn tool_runner(
        self: &Arc<Self>,
        loaded: &Loaded,
        assistant: &str,
        renamed: Option<HashMap<String, String>>,
    ) -> Arc<LocalTools> {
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
        let mut st = StepState {
            assistant: oc_schema::id::message(),
            retry: Policy::default(),
            recover_continuation: true,
            recover_overflow: true,
            recover_signature: true,
            // `MAX_MEDIA_RECOVERIES` (v2.4.6 llm.ts:47).
            media_recoveries: 4,
            retry_attempt: None,
        };
        let mut initial = Some(first);
        loop {
            let loaded = match initial.take() {
                Some(l) => l,
                None => {
                    let sel = self.prepare_context(&session_id).await?;
                    self.load(sel).await?
                }
            };
            if self.auto_compact(&loaded, &session_id, &cancel).await? {
                st.assistant = oc_schema::id::message();
                continue;
            }
            self.precompute(&loaded, false)
                .await
                .map_err(DrainError::Failed)?;
            let prepared = self.prepare_attempt(&loaded, &session_id, step).await?;
            let outcome = self
                .attempt_step(&loaded, &session_id, prepared, &mut st, &cancel)
                .await;
            if let Some(continues) = self
                .settle_outcome(&loaded, &session_id, outcome, &mut st, &cancel)
                .await?
            {
                return Ok(continues);
            }
            if cancel.is_cancelled() {
                return Err(DrainError::Interrupted);
            }
        }
    }

    /// Automatic compaction before a step. Returns whether it completed (the step starts over on a new assistant).
    async fn auto_compact(
        self: &Arc<Self>,
        loaded: &Loaded,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<bool, DrainError> {
        match self
            .compact(loaded, crate::compaction::Trigger::Auto, cancel.clone())
            .await
        {
            Ok(crate::compaction::CompactOutcome::Failed(e)) => {
                Err(DrainError::Failed(crate::errors::StepFailed(e).into()))
            }
            Ok(crate::compaction::CompactOutcome::Completed) => {
                crate::media_limit::MEDIA_LIMITS.clear_session(session_id);
                Ok(true)
            }
            Ok(crate::compaction::CompactOutcome::Skipped) => Ok(false),
            Err(e) if e.downcast_ref::<crate::compaction::Interrupted>().is_some() => {
                Err(DrainError::Interrupted)
            }
            Err(e) => Err(DrainError::Failed(e)),
        }
    }

    /// Builds and shapes the attempt's request: plugin hooks, unsupported parts, then bounded media.
    async fn prepare_attempt(
        &self,
        loaded: &Loaded,
        session_id: &str,
        step: u32,
    ) -> Result<AttemptRequest, DrainError> {
        let step_limit = loaded.sel.agent.steps.is_some_and(|s| step >= s);
        let (mut request, _) = self.request(loaded, step_limit);
        let empty_signature =
            crate::thinking_signature::ThinkingSignature::sends_empty_signature(&request);
        // The route this attempt asks, kept for a signature refusal (`recoverSignature`).
        let attempt_request = request.clone();
        let shaped = self
            .shape_primary(loaded, &mut request)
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
                .bounds(session_id, &media_route)
                .as_ref(),
        );
        let sent_media = crate::media_limit::measure_media(&request.messages);
        Ok(AttemptRequest {
            request,
            attempt_request,
            empty_signature,
            shaped,
            media_route,
            sent_media,
            step_limit,
        })
    }

    /// One provider attempt with the recoveries and hooks the step offers it.
    async fn attempt_step(
        self: &Arc<Self>,
        loaded: &Loaded,
        session_id: &str,
        prepared: AttemptRequest,
        st: &mut StepState,
        cancel: &CancellationToken,
    ) -> Result<Outcome, StepError> {
        let AttemptRequest {
            request,
            attempt_request,
            empty_signature,
            shaped,
            media_route,
            sent_media,
            step_limit,
        } = prepared;
        let resolved = &loaded.resolved;
        let key = resolved
            .language_model
            .route
            .provider_metadata_key
            .clone()
            .unwrap_or_else(|| resolved.language_model.provider.clone());
        step::attempt(step::Input {
            bus: self.app.bus.clone(),
            client: self.client.clone(),
            session_id: session_id.to_string(),
            assistant_message_id: st.assistant.clone(),
            agent: loaded.sel.agent.id.clone(),
            model: resolved.model_ref(),
            provider_metadata_key: key,
            cost: step_costs(loaded),
            request,
            tool_choice_none: step_limit,
            tools: self.tool_runner(loaded, &st.assistant, shaped.tools),
            retry_hook: self.retry_hook(loaded, session_id),
            http_hook: shaped.http,
            web_socket: self.session_web_socket(loaded, session_id),
            snapshots: self.snapshotter(loaded),
            recover_continuation: st.recover_continuation,
            retry: &mut st.retry,
            cancel: cancel.clone(),
            location_closed: {
                let location = loaded.sel.location.clone();
                Arc::new(move || location.is_closed())
            },
            interruption: {
                let app = self.app.clone();
                let key = session_id.to_string();
                Some(Arc::new(move || {
                    app.coordinator.get().and_then(|c| c.interruption(&key))
                }))
            },
            handoff_prepared: {
                let shell = self.shell.clone();
                Some(Arc::new(move || shell.handoff_prepared()))
            },
            retry_attempt: st.retry_attempt,
            recover_overflow: self.overflow_recovery(loaded, cancel, st.recover_overflow),
            sends_empty_signature: empty_signature,
            recover_media: Some(media_recovery(
                session_id,
                media_route,
                sent_media,
                st.media_recoveries > 0,
            )),
            recover_signature: self.signature_recovery(attempt_request, st.recover_signature),
        })
        .await
    }

    /// `webSocket: "session"` + `model.transport === "websocket"` (model-request.ts): the session's socket
    /// carries the step when the route offers one; HTTP hooks still wrap any HTTP fallback.
    fn session_web_socket(
        &self,
        loaded: &Loaded,
        session_id: &str,
    ) -> Option<Arc<dyn oc_ai::route::websocket::ChannelExecutor>> {
        let key = &loaded.sel.location.key;
        (loaded.resolved.transport.as_deref() == Some("websocket")).then(|| {
            let interceptor = crate::plugin_request::ws_hooks(
                &self.app.plugins,
                key,
                crate::plugin_request::Kind::Primary,
                session_id,
                &loaded.sel.agent.id,
                &loaded.resolved.model_ref(),
            );
            let idle = crate::model_transport::IdleTimeout::from_chunk_timeout(
                loaded.resolved.chunk_timeout,
            );
            self.app.model_transport.bind(session_id, interceptor, idle)
        })
    }

    /// The `session.retry` plugin hook, when a plugin has one for the model's provider.
    fn retry_hook(&self, loaded: &Loaded, session_id: &str) -> Option<step::RetryHook> {
        let key = loaded.sel.location.key.clone();
        crate::plugin_request::has_retry_hook(
            &self.app.plugins,
            &key,
            &loaded.resolved.model.provider_id,
        )
        .then(|| {
            let plugins = self.app.plugins.clone();
            let (session, agent, model) = (
                session_id.to_string(),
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
        })
    }

    /// Compacts after a context-overflow rejection; resolves to whether it completed.
    fn overflow_recovery<'a>(
        self: &Arc<Self>,
        loaded: &'a Loaded,
        cancel: &CancellationToken,
        enabled: bool,
    ) -> Recover<'a> {
        let this = self.clone();
        let cancel = cancel.clone();
        Box::new(move || {
            Box::pin(async move {
                enabled
                    && matches!(
                        this.compact(loaded, crate::compaction::Trigger::Overflow, cancel)
                            .await,
                        Ok(crate::compaction::CompactOutcome::Completed)
                    )
            })
        })
    }

    /// Records that the route rejects empty thinking signatures, so the retry drops unsigned thinking.
    fn signature_recovery<'a>(&self, failed: oc_ai::LLMRequest, enabled: bool) -> Recover<'a> {
        let signatures = self.signatures.clone();
        Box::new(move || {
            Box::pin(async move {
                if !enabled {
                    return false;
                }
                signatures.reject(&failed);
                true
            })
        })
    }

    /// Acts on one attempt's outcome. `Some(continues)` ends the step; `None` runs another attempt.
    async fn settle_outcome(
        self: &Arc<Self>,
        loaded: &Loaded,
        session_id: &str,
        outcome: Result<Outcome, StepError>,
        st: &mut StepState,
        cancel: &CancellationToken,
    ) -> Result<Option<bool>, DrainError> {
        match outcome {
            Ok(Outcome::Completed { needs_continuation }) => {
                // The session is about to go idle, which leaves the background summary time to finish.
                if !needs_continuation {
                    self.precompute(loaded, true)
                        .await
                        .map_err(DrainError::Failed)?;
                }
                return Ok(Some(needs_continuation));
            }
            Ok(Outcome::Retry {
                error,
                decision,
                fresh_assistant,
            }) => {
                crate::retry::wait(
                    &self.app.bus,
                    session_id,
                    &st.assistant,
                    decision,
                    error,
                    cancel,
                )
                .await?;
                // A failure after output started keeps that message; the retry streams into a new one and history
                // replays the failed one cut at its last local call that ran (no continuation prompt since 2.3.0).
                if fresh_assistant {
                    st.assistant = oc_schema::id::message();
                }
                st.retry_attempt = Some(decision.attempt);
            }
            Ok(Outcome::OutputLimit { needs_continuation }) => {
                // The current response is included. User input or any other finish breaks the streak.
                if self
                    .output_limit_exhausted(session_id)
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
                    return Ok(Some(true));
                }
                self.app.bus.commit_one(SessionEvent::Synthetic {
                    session_id: session_id.to_string(),
                    text: CONTINUE_AFTER_OUTPUT_LIMIT.into(),
                    description: None,
                    metadata: None,
                })?;
                st.assistant = oc_schema::id::message();
                st.retry_attempt = None;
            }
            Ok(Outcome::Compacted) => {
                st.recover_overflow = false;
                crate::media_limit::MEDIA_LIMITS.clear_session(session_id);
                st.assistant = oc_schema::id::message();
                st.retry_attempt = None;
            }
            Ok(Outcome::TrimMedia) => {
                st.media_recoveries = st.media_recoveries.saturating_sub(1);
                st.retry_attempt = None;
            }
            Ok(Outcome::RecoverFull) => {
                st.recover_continuation = false;
                st.retry_attempt = None;
            }
            Ok(Outcome::RequireSignature) => {
                // The route now requires signatures, so the next attempt drops the unsigned thinking it refused.
                st.recover_signature = false;
                st.retry_attempt = None;
            }
            Err(StepError::Interrupted) => return Err(DrainError::Interrupted),
            Err(StepError::Declined) => {
                // Upstream records `stopReason("user")` when a decline ends
                // the drain, so settlement is a user interruption (idle
                // append), not a shutdown.
                self.app
                    .coordinator()
                    .record_stop_reason(session_id, crate::coordinator::Reason::User);
                return Err(DrainError::Interrupted);
            }
            Err(StepError::Failed(f)) => return Err(DrainError::Failed(f.into())),
            Err(StepError::Defect(e)) => return Err(DrainError::Failed(e)),
        }
        Ok(None)
    }
}

/// What `run_step` carries from one attempt to the next.
struct StepState {
    assistant: String,
    retry: Policy,
    recover_continuation: bool,
    recover_overflow: bool,
    recover_signature: bool,
    media_recoveries: u32,
    retry_attempt: Option<u32>,
}

/// The request of one attempt and what its recovery paths need.
struct AttemptRequest {
    request: oc_ai::LLMRequest,
    /// The request before plugin shaping, kept for a signature refusal.
    attempt_request: oc_ai::LLMRequest,
    empty_signature: bool,
    shaped: crate::plugin_request::Shaped,
    media_route: String,
    sent_media: (crate::media_limit::MediaCounts, u64),
    step_limit: bool,
}

type Recover<'a> = Box<dyn FnOnce() -> futures::future::BoxFuture<'a, bool> + Send + 'a>;

/// The model's pricing tiers in the usage calculator's form.
fn step_costs(loaded: &Loaded) -> Vec<crate::usage::Cost> {
    loaded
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
        .collect()
}

/// Learns media bounds from a `media-limit` / `payload-too-large` rejection; resolves to whether the retry will
/// send less.
fn media_recovery<'a>(
    session_id: &str,
    route: String,
    sent_media: (crate::media_limit::MediaCounts, u64),
    enabled: bool,
) -> Box<dyn FnOnce(oc_ai::AIError) -> futures::future::BoxFuture<'a, bool> + Send + 'a> {
    let session = session_id.to_string();
    let (counts, bytes) = sent_media;
    Box::new(move |failure: oc_ai::AIError| {
        Box::pin(async move {
            if !enabled {
                return false;
            }
            let limits = &crate::media_limit::MEDIA_LIMITS;
            if failure.classification() == Some(oc_ai::error::FailureClassification::MediaLimit) {
                let detail = [Some(failure.message.as_str()), failure.body.as_deref()]
                    .into_iter()
                    .flatten()
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                return limits.record_count_failure(&session, &route, &detail, counts);
            }
            limits.record_payload_failure(&session, &route, bytes)
        })
    })
}

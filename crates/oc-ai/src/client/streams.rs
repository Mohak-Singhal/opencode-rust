//! [`Client`] stream transports: plain HTTP, continued (Gemini checkpoint) and Interactions streams, and WebSocket channels.

use super::driver::StreamDriver;
use super::frames::{body_stream, http_frames, observe_checkpoint};
use super::{Client, Compiled, LLMStream, StreamOptions};
use crate::compile::prepare_request;
use crate::error::{AIError, HttpContext, TransportOperation};
use crate::protocols::open_responses_channel::{ChannelOptions, PreparedChannel};
use crate::protocols::route_label;
use crate::route::framing::{Frame, Framer};
use crate::route::transport;
use crate::route::transport::{HttpHook, PreparedRequest, Timeouts};
use crate::route::websocket::{
    ChannelConnect, ChannelExchange, ChannelExecution, ChannelExecutor, FrameStream,
};
use crate::types::LLMRequest;
use futures::StreamExt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

impl Client {
    pub(super) async fn open_stream(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        options: StreamOptions,
    ) -> Result<LLMStream, AIError> {
        let hook = options.http;
        if let Some(prepared) = request.model.route.stream.clone() {
            // `compile` then `route.streamPrepared`: no HTTP transport, no terminal-event rule.
            crate::compile::reject_local_file_references(&request)?;
            let planned = crate::tool_updates::plan(&request);
            let resolved = prepare_request(&planned);
            let body = resolved.model.route.protocol.body(&resolved)?;
            return Ok(prepared.stream(resolved, body, hook, cancel));
        }
        if let (Some(executor), Some(channel)) =
            (options.web_socket, request.model.route.channel.clone())
        {
            // `OpenResponsesChannel.transport`: prepare both the channel and the HTTP request.
            crate::compile::reject_local_file_references(&request)?;
            let planned = crate::tool_updates::plan(&request);
            let resolved = prepare_request(&planned);
            let body = resolved.model.route.protocol.body(&resolved)?;
            let parts = transport::json_request_parts(&resolved, body.clone()).await?;
            let mut prepared = parts.clone();
            prepared
                .headers
                .insert("content-type".into(), "application/json".into());
            prepared.encoding = resolved.http.as_ref().and_then(|h| h.encoding);
            for m in &self.middleware {
                m.on_request(&resolved, &mut prepared).await?;
            }
            let compiled = Compiled {
                request: resolved,
                body,
                prepared,
            };
            if channel.offers(&parts.url) {
                let ws = channel.prepare(&parts.url, &parts.json_body, &parts.headers)?;
                return Ok(self.channel_stream(compiled, &channel, ws, executor, cancel, hook));
            }
            tracing::warn!(url = %parts.url, "{} does not offer WebSocket for this endpoint; using HTTP", channel.name);
            return self.http_stream(compiled, cancel, hook).await;
        }
        let compiled = self.compile(&request).await?;
        self.http_stream(compiled, cancel, hook).await
    }

    async fn http_stream(
        &self,
        compiled: Compiled,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<LLMStream, AIError> {
        if compiled.request.model.route.continuation {
            return self.continued_stream(compiled, cancel, hook).await;
        }
        if compiled.request.model.route.interactions_continuation {
            return self.interactions_stream(compiled, cancel, hook).await;
        }
        let timeouts = Timeouts::from_request(&compiled.request);
        let url = compiled.prepared.url.clone();
        let started = tokio::time::Instant::now();
        let execution = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&url)));
            }
            result = transport::execute_with(&self.http, &compiled.prepared, timeouts, hook.as_deref()) => result?,
        };
        let mut driver = StreamDriver::new(&compiled.request);
        driver.http = Some(execution.http.clone());
        let mut body = body_stream(execution, timeouts, started, cancel);
        let stream = async_stream::stream! {
            loop {
                match body.next().await {
                    None => break,
                    Some(Err(e)) => { yield Err(e); return; }
                    Some(Ok(bytes)) => {
                        let (events, failure) = driver.push_events(&bytes);
                        for e in events { yield Ok(e); }
                        if let Some(e) = failure { yield Err(e); return; }
                        if driver.is_stopped() { break; }
                    }
                }
            }
            let (events, failure) = driver.finish_events();
            for e in events { yield Ok(e); }
            if let Some(e) = failure { yield Err(e); }
        };
        Ok(Box::pin(stream))
    }

    /// `Gemini.transport`: SSE that continues responses Gemini splits across requests. Chunks carry
    /// `continuationToken` checkpoints, and a request that reaches its output cap finishes with
    /// `CONTINUATION`. The transport resends the original body with the latest token, which also
    /// resumes a request that ended or dropped (not timed out) before finishing.
    #[allow(clippy::result_large_err)]
    async fn continued_stream(
        &self,
        compiled: Compiled,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<LLMStream, AIError> {
        const CONTINUATION: &str = "CONTINUATION";
        let timeouts = Timeouts::from_request(&compiled.request);
        let url = compiled.prepared.url.clone();
        let started = tokio::time::Instant::now();
        // Every request of the response is a child of one span (`Effect.fn` around the transport), whichever task
        // polls the stream.
        let context = Some(oc_util::trace::child());
        let first = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&url)));
            }
            result = oc_util::trace::within(context.clone(), transport::execute_with(&self.http, &compiled.prepared, timeouts, hook.as_deref())) => result?,
        };
        let mut driver = StreamDriver::new(&compiled.request);
        driver.http = Some(first.http.clone());
        let label = route_label(&compiled.request);
        let client = self.clone();
        let stream = async_stream::stream! {
            let mut execution = first;
            let mut started = started;
            loop {
                let mut framer = Framer::new(&compiled.request.model.route.framing);
                let mut body = body_stream(execution, timeouts, started, cancel.clone());
                let mut token: Option<String> = None;
                let mut finish_reason: Option<String> = None;
                let mut dropped: Option<AIError> = None;
                loop {
                    let (frames, end) = match body.next().await {
                        None => match framer.finish() {
                            Ok(frames) => (frames, true),
                            Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                        },
                        // A connection failure may resume; a timeout keeps its meaning and ends the response.
                        Some(Err(e)) if matches!(&*e.kind, crate::error::ErrorKind::Transport { code, .. } if !matches!(code.as_deref(), Some("Timeout" | "Aborted"))) => {
                            dropped = Some(e);
                            break;
                        }
                        Some(Err(e)) => { yield Err(e.with_http(driver.http.clone())); return; }
                        Some(Ok(bytes)) => match framer.push(&bytes) {
                            Ok(frames) => (frames, false),
                            Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                        },
                    };
                    for frame in frames {
                        observe_checkpoint(&frame, &mut token, &mut finish_reason);
                        match driver.push_frame(frame) {
                            Ok(events) => for e in events { yield Ok(e); },
                            Err(e) => { yield Err(e); return; }
                        }
                    }
                    if end { break; }
                }
                if token.is_some() && (finish_reason.is_none() || finish_reason.as_deref() == Some(CONTINUATION)) {
                    match driver.next_request() {
                        Ok(events) => for e in events { yield Ok(e); },
                        Err(e) => { yield Err(e); return; }
                    }
                    let mut body = compiled.body.clone();
                    if let Some(o) = body.as_object_mut() {
                        o.insert("continuationToken".into(), serde_json::Value::String(token.unwrap_or_default()));
                    }
                    let prepared = match oc_util::trace::within(context.clone(), client.prepare(&compiled.request, body)).await {
                        Ok(prepared) => prepared,
                        Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                    };
                    started = tokio::time::Instant::now();
                    let next = tokio::select! {
                        _ = cancel.cancelled() => Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&prepared.url))),
                        result = oc_util::trace::within(context.clone(), transport::execute_with(&client.http, &prepared, timeouts, hook.as_deref())) => result,
                    };
                    match next {
                        Ok(next) => { execution = next; continue; }
                        Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                    }
                }
                if let Some(e) = dropped { yield Err(e.with_http(driver.http.clone())); return; }
                if finish_reason.as_deref() == Some(CONTINUATION) {
                    yield Err(AIError::invalid_output(&label, "Gemini continued the response without a token").with_http(driver.http.clone()));
                    return;
                }
                break;
            }
            let (events, failure) = driver.finish_events();
            for e in events { yield Ok(e); }
            if let Some(e) = failure { yield Err(e); }
        };
        Ok(Box::pin(stream))
    }

    /// `GoogleInteractions.transport`: SSE that continues Interactions responses split across requests. Status
    /// updates and completions carry `continuation_token` checkpoints, and a request that stops early finishes with
    /// `requires_continuation`. The transport resends the body with the latest token (a stored interaction resumes
    /// from its owner instead of the input), which also resumes a request that dropped (not timed out) at a
    /// checkpoint with no later output. Three reconnects at one checkpoint without progress end the response.
    #[allow(clippy::result_large_err)]
    async fn interactions_stream(
        &self,
        compiled: Compiled,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<LLMStream, AIError> {
        use crate::protocols::google_interactions::{
            CONTINUATION, Checkpoint, MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS, continuation_body,
        };
        struct Resume {
            token: String,
            owner: Option<String>,
            reconnects_without_progress: u32,
            last_error: Option<AIError>,
        }
        let timeouts = Timeouts::from_request(&compiled.request);
        let url = compiled.prepared.url.clone();
        let started = tokio::time::Instant::now();
        // Every request of the response is a child of one span (`Effect.fn` around the transport), whichever task
        // polls the stream.
        let context = Some(oc_util::trace::child());
        let first = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&url)));
            }
            result = oc_util::trace::within(context.clone(), transport::execute_with(&self.http, &compiled.prepared, timeouts, hook.as_deref())) => result?,
        };
        let mut driver = StreamDriver::new(&compiled.request);
        driver.http = Some(first.http.clone());
        let label = route_label(&compiled.request);
        let client = self.clone();
        let stream = async_stream::stream! {
            let mut execution = first;
            let mut started = started;
            let mut resume: Option<Resume> = None;
            loop {
                let mut framer = Framer::new(&compiled.request.model.route.framing);
                let mut body = body_stream(execution, timeouts, started, cancel.clone());
                let mut seen = Checkpoint::new(resume.as_ref().map(|r| r.token.clone()));
                let mut dropped: Option<AIError> = None;
                'read: loop {
                    let (frames, end) = match body.next().await {
                        None => match framer.finish() {
                            Ok(frames) => (frames, true),
                            Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                        },
                        // A connection failure may resume; a timeout keeps its meaning and ends the response.
                        Some(Err(e)) if matches!(&*e.kind, crate::error::ErrorKind::Transport { code, .. } if !matches!(code.as_deref(), Some("Timeout" | "Aborted"))) => {
                            dropped = Some(e);
                            break;
                        }
                        Some(Err(e)) => { yield Err(e.with_http(driver.http.clone())); return; }
                        Some(Ok(bytes)) => match framer.push(&bytes) {
                            Ok(frames) => (frames, false),
                            Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                        },
                    };
                    for frame in frames {
                        seen.observe(&frame);
                        match driver.push_frame(frame) {
                            Ok(events) => for e in events { yield Ok(e); },
                            Err(e) => { yield Err(e); return; }
                        }
                        // `takeUntil(interaction.completed)`: nothing after the completion belongs to this response.
                        if seen.terminal { break 'read; }
                    }
                    if end { break; }
                }
                let needs_continuation = seen.status.as_deref() == Some(CONTINUATION);
                let resumable = needs_continuation || (!seen.terminal && matches!(seen.status.as_deref(), None | Some("in_progress")));
                let new_token = seen.token.as_deref() != resume.as_ref().map(|r| r.token.as_str());
                // An interrupted tool call may carry arguments across the checkpoint. Don't finalize it on EOF.
                if let Some(token) = seen.token.clone().filter(|_| {
                    resumable
                        && !seen.content_since_token
                        && (seen.terminal || seen.pending_tools.is_empty())
                        && (!needs_continuation || new_token)
                }) {
                    let reconnects_without_progress = if new_token { 0 } else { resume.as_ref().map_or(0, |r| r.reconnects_without_progress) + 1 };
                    let last_error = dropped.take().or_else(|| if new_token { None } else { resume.as_mut().and_then(|r| r.last_error.take()) });
                    if reconnects_without_progress > MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS {
                        // Without a dropped connection to report, the route's incomplete-stream check reports the end.
                        if let Some(last) = last_error {
                            let mut error = AIError::incomplete_stream(&label, last.message.clone()).with_cause(&last.message);
                            error.http = last.http.clone();
                            yield Err(error);
                            return;
                        }
                        break;
                    }
                    match driver.next_request() {
                        Ok(events) => for e in events { yield Ok(e); },
                        Err(e) => { yield Err(e); return; }
                    }
                    let owner = if new_token { seen.owner.clone() } else { resume.as_ref().and_then(|r| r.owner.clone()) };
                    let body = continuation_body(&compiled.body, &token, owner.as_deref());
                    resume = Some(Resume { token, owner, reconnects_without_progress, last_error });
                    let prepared = match oc_util::trace::within(context.clone(), client.prepare(&compiled.request, body)).await {
                        Ok(prepared) => prepared,
                        Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                    };
                    started = tokio::time::Instant::now();
                    let next = tokio::select! {
                        _ = cancel.cancelled() => Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&prepared.url))),
                        result = oc_util::trace::within(context.clone(), transport::execute_with(&client.http, &prepared, timeouts, hook.as_deref())) => result,
                    };
                    match next {
                        Ok(next) => { execution = next; continue; }
                        Err(e) => { yield Err(e.with_http(driver.http.clone())); return; }
                    }
                }
                if let Some(e) = dropped { yield Err(e.with_http(driver.http.clone())); return; }
                if seen.terminal && needs_continuation && seen.token.is_none() {
                    yield Err(AIError::invalid_output(&label, "Google Interactions continued without a token").with_http(driver.http.clone()));
                    return;
                }
                // No safe checkpoint. Leave EOF for the route's incomplete-stream check.
                break;
            }
            let (events, failure) = driver.finish_events();
            for e in events { yield Ok(e); }
            if let Some(e) = failure { yield Err(e); }
        };
        Ok(Box::pin(stream))
    }

    /// `jsonRequestParts` + `jsonPost` and the client middleware for a body the client builds itself.
    #[allow(clippy::result_large_err)]
    async fn prepare(
        &self,
        request: &LLMRequest,
        body: serde_json::Value,
    ) -> Result<PreparedRequest, AIError> {
        let mut prepared = transport::prepare_json(request, body).await?;
        for m in &self.middleware {
            m.on_request(request, &mut prepared).await?;
        }
        Ok(prepared)
    }

    /// The channel half of `OpenResponsesChannel.transport.execute`: the executor carries the exchange,
    /// its frames are parsed like SSE data, and a successful end acknowledges the exchange.
    fn channel_stream(
        &self,
        compiled: Compiled,
        channel: &ChannelOptions,
        prepared: PreparedChannel,
        executor: Arc<dyn ChannelExecutor>,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> LLMStream {
        let fallback_http: Arc<parking_lot::Mutex<Option<HttpContext>>> = Arc::default();
        let fallback = {
            let (client, compiled, cancel, slot) = (
                self.http.clone(),
                compiled.clone(),
                cancel.clone(),
                fallback_http.clone(),
            );
            Box::new(move || http_frames(client, compiled, hook, cancel, slot))
                as Box<dyn FnOnce() -> FrameStream + Send>
        };
        let url = prepared.url.clone();
        let exchange = ChannelExchange {
            id: compiled
                .request
                .id
                .clone()
                .unwrap_or_else(|| "request".into()),
            connect: ChannelConnect {
                url: prepared.url.clone(),
                headers: prepared.headers.clone(),
                rotate_after_ms: prepared.rotate_after_ms,
            },
            fallback,
            driver: Box::new(channel.driver(&prepared)),
        };
        let ChannelExecution {
            mut frames,
            complete,
        } = executor.execute(exchange);
        let mut driver = StreamDriver::new(&compiled.request);
        let stream = async_stream::stream! {
            loop {
                let item = tokio::select! {
                    _ = cancel.cancelled() => {
                        yield Err(AIError::transport(TransportOperation::Read, "Request aborted", Some("Aborted"), Some(&url)));
                        return;
                    }
                    item = frames.next() => item,
                };
                driver.http = fallback_http.lock().clone();
                match item {
                    None => break,
                    Some(Err(e)) => { yield Err(e.with_http(driver.http.clone())); return; }
                    Some(Ok(frame)) => {
                        match driver.push_frame(Frame::Text(frame)) {
                            Ok(events) => for e in events { yield Ok(e); },
                            Err(e) => { yield Err(e); return; }
                        }
                        if driver.is_stopped() { break; }
                    }
                }
            }
            // The exchange ends before its acknowledgement (`Stream.onEnd(execution.complete)`).
            drop(frames);
            let (events, failure) = driver.finish_events();
            for e in events { yield Ok(e); }
            match failure {
                None => complete(),
                Some(e) => { yield Err(e); }
            }
        };
        Box::pin(stream)
    }
}

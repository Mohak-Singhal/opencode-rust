//! [`Client`] compaction calls: the compaction trigger and native compaction.

use super::Client;
use crate::compile::prepare_request;
use crate::error::{AIError, TransportOperation};
use crate::route::transport;
use crate::route::transport::{HttpHook, Timeouts};
use crate::types::{LLMEvent, LLMRequest};
use futures::StreamExt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

impl Client {
    /// Stream a Responses compaction-trigger checkpoint without exposing any generation
    /// output to the session. The request's canonical input is appended with a trigger
    /// and decoded by the normal SSE parser so split frames and usage remain faithful.
    pub async fn compact_trigger(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<(crate::types::CompactionPart, Option<crate::types::Usage>), AIError> {
        if request.model.route.protocol.id() != "openai-responses" {
            return Err(AIError::invalid_request(
                "Native trigger compaction is unsupported for this provider",
            ));
        }
        if let Some(body) = request.http.as_ref().and_then(|http| http.body.as_ref()) {
            if ["input", "previous_response_id", "conversation"]
                .iter()
                .any(|key| body.contains_key(*key))
            {
                return Err(AIError::invalid_request(
                    "Trigger compaction requires complete canonical history, not an input or continuation override",
                ));
            }
            if body
                .get("stream")
                .is_some_and(|value| value != &serde_json::Value::Bool(true))
            {
                return Err(AIError::invalid_request(
                    "Trigger compaction requires a streamed response",
                ));
            }
        }
        let body = crate::protocols::openai_responses::body_fields(&request)?;
        let Some(Some(serde_json::Value::Array(mut input))) = body.get("input").cloned() else {
            return Err(AIError::invalid_request(
                "Trigger compaction requires canonical request input",
            ));
        };
        input.push(serde_json::json!({"type":"compaction_trigger"}));
        let mut request = request;
        let http = request.http.get_or_insert_with(Default::default);
        let overlay = http.body.get_or_insert_with(crate::json::Object::new);
        overlay.insert("input".into(), serde_json::Value::Array(input));
        overlay.insert("stream".into(), serde_json::Value::Bool(true));
        let metadata_key = crate::protocols::open_responses::metadata_key(&request);
        let mut events = self.stream_with(request, cancel, hook).await?;
        let mut checkpoint = None;
        let mut usage = None;
        let mut finished = false;
        while let Some(event) = events.next().await {
            match event? {
                LLMEvent::Compaction(item) => {
                    if checkpoint
                        .as_ref()
                        .is_some_and(|prior: &crate::types::CompactionPart| {
                            prior.id != item.id || prior.encrypted != item.encrypted
                        })
                    {
                        return Err(AIError::invalid_output(
                            "openai-responses",
                            "Compaction response must contain exactly one checkpoint",
                        ));
                    }
                    checkpoint = Some(item);
                }
                LLMEvent::StepFinish { usage: u, .. } => {
                    if u.is_some() {
                        usage = u;
                    }
                }
                LLMEvent::Finish {
                    usage: u,
                    provider_metadata,
                    ..
                } => {
                    if !provider_metadata
                        .as_ref()
                        .and_then(|meta| meta.get(&metadata_key))
                        .and_then(|meta| meta.get("responseId"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| !id.trim().is_empty())
                    {
                        return Err(AIError::invalid_output(
                            "openai-responses",
                            "Compaction response is missing its response ID",
                        ));
                    }
                    if u.is_some() {
                        usage = u;
                    }
                    finished = true;
                }
                LLMEvent::ProviderError { message, .. } => {
                    return Err(AIError::invalid_output("openai-responses", message));
                }
                _ => {}
            }
        }
        if !finished {
            return Err(AIError::invalid_output(
                "openai-responses",
                "Compaction response ended without a completed stream",
            ));
        }
        let checkpoint = checkpoint.ok_or_else(|| {
            AIError::invalid_output(
                "openai-responses",
                "Compaction response ended without a checkpoint",
            )
        })?;
        Ok((checkpoint, usage))
    }

    /// Provider-side OpenAI Responses compaction. Sends a restricted JSON request to
    /// the selected route's /compact endpoint and returns canonical replacement messages.
    pub async fn compact_native(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<crate::protocols::responses_compaction::Result, AIError> {
        use crate::protocols::responses_compaction as compact;
        if request.model.route.protocol.id() != "openai-responses" {
            return Err(AIError::invalid_request(
                "Native compaction is unsupported for this provider",
            ));
        }
        crate::compile::reject_local_file_references(&request)?;
        let resolved = prepare_request(&request);
        let body = compact::body(&resolved)?;
        let endpoint = compact::endpoint(&resolved);
        let mut prepared = transport::prepare_json(&endpoint, body).await?;
        compact::validate_body(&prepared.json_body)?;
        for middleware in &self.middleware {
            middleware.on_request(&endpoint, &mut prepared).await?;
        }
        let url = prepared.url.clone();
        let timeouts = Timeouts::from_request(&endpoint);
        let execution = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AIError::transport(TransportOperation::Request, "Request aborted", Some("Aborted"), Some(&url)));
            }
            response = transport::execute_with(&self.http, &prepared, timeouts, hook.as_deref()) => response?,
        };
        let http = execution.http.clone();
        let mut body = execution.body;
        let mut bytes = Vec::<u8>::new();
        loop {
            let next = match timeouts.chunk {
                Some(limit) => tokio::select! {
                    _ = cancel.cancelled() => return Err(AIError::transport(
                        TransportOperation::Read, "Compaction request aborted", Some("Aborted"), Some(&url))),
                    result = tokio::time::timeout(limit, body.next()) => result.map_err(|_| AIError::transport(
                        TransportOperation::Read,"Timed out reading compaction response",Some("Timeout"),Some(&url)).with_timeout_scope(crate::error::TimeoutScope::Chunk))?,
                },
                None => tokio::select! {
                    _ = cancel.cancelled() => return Err(AIError::transport(
                        TransportOperation::Read,"Compaction request aborted",Some("Aborted"),Some(&url))),
                    result = body.next() => result,
                },
            };
            match next {
                None => break,
                Some(Ok(chunk)) => bytes.extend_from_slice(&chunk),
                Some(Err(err)) => return Err(err),
            }
        }
        let response: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            AIError::invalid_output("openai-responses", "Invalid compaction response JSON")
                .with_http(Some(http.clone()))
        })?;
        compact::decode(&response, &resolved).map_err(|e| e.with_http(Some(http)))
    }
}

//! `LLMClient`: compile → prepare → HTTP → framing → protocol parser → terminal rule
//! (`route/client.ts`).

use crate::compile::prepare_request;
use crate::error::AIError;
use crate::protocols::route_label;
use crate::response::{LLMResponse, ResponseState};
use crate::route::transport::{self, HttpHook, HttpMiddleware, PreparedRequest};
use crate::route::websocket::ChannelExecutor;
use crate::types::{LLMEvent, LLMRequest};
use futures::{Stream, StreamExt};
use std::pin::Pin;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

mod compact;
mod driver;
mod frames;
mod streams;

pub use driver::StreamDriver;

/// Stream of normalized events.
pub type LLMStream = Pin<Box<dyn Stream<Item = Result<LLMEvent, AIError>> + Send>>;

/// A compiled request: the resolved request, protocol body and prepared HTTP request.
#[derive(Debug, Clone)]
pub struct Compiled {
    pub request: LLMRequest,
    pub body: serde_json::Value,
    pub prepared: PreparedRequest,
}

/// The LLM client.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    middleware: Vec<Arc<dyn HttpMiddleware>>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        let http = oc_util::http::client();
        Self {
            http,
            middleware: vec![],
        }
    }

    pub fn with_http_client(http: reqwest::Client) -> Self {
        Self {
            http,
            middleware: vec![],
        }
    }

    /// Add an HTTP middleware applied to every prepared request (in insertion order).
    pub fn with_middleware(mut self, middleware: Arc<dyn HttpMiddleware>) -> Self {
        self.middleware.push(middleware);
        self
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Compile a request: options/defaults, tool history, schema projection, cache policy, body lowering,
    /// headers/auth (`compile`).
    pub async fn compile(&self, request: &LLMRequest) -> Result<Compiled, AIError> {
        crate::compile::reject_local_file_references(request)?;
        let planned = crate::tool_updates::plan(request);
        let resolved = prepare_request(&planned);
        let body = resolved.model.route.protocol.body(&resolved)?;
        let mut prepared = transport::prepare_json(&resolved, body.clone()).await?;
        for m in &self.middleware {
            m.on_request(&resolved, &mut prepared).await?;
        }
        Ok(Compiled {
            request: resolved,
            body,
            prepared,
        })
    }

    /// Start a streaming call. Resolves once response headers arrive; HTTP failures are returned here.
    /// Cancellation ends the stream with a Transport error (code `"Aborted"`).
    pub async fn stream(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
    ) -> Result<LLMStream, AIError> {
        self.stream_opts(request, cancel, StreamOptions::default())
            .await
    }

    /// [`Client::stream`] with a per-call [`HttpHook`] (upstream `StreamOptions.http`).
    pub async fn stream_with(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<LLMStream, AIError> {
        self.stream_opts(
            request,
            cancel,
            StreamOptions {
                http: hook,
                web_socket: None,
            },
        )
        .await
    }

    /// [`Client::stream`] with [`StreamOptions`]: the HTTP hook and, for routes with a WebSocket
    /// channel, the channel executor that carries the request (upstream `StreamOptions.webSocket`).
    /// On the channel path every failure (including the HTTP fallback's) arrives in the stream.
    pub async fn stream_opts(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        options: StreamOptions,
    ) -> Result<LLMStream, AIError> {
        // Boxed: opening a stream (compile, hooks, the HTTP exchange) is a large future, and every caller up to the
        // session's turn would otherwise hold it inline and build it on the polling thread's stack.
        Box::pin(self.open_stream(request, cancel, options)).await
    }

    /// Stream and fold into an [`LLMResponse`].
    pub async fn generate(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
    ) -> Result<LLMResponse, AIError> {
        self.generate_opts(request, cancel, StreamOptions::default())
            .await
    }

    /// [`Client::generate`] with a per-call [`HttpHook`].
    pub async fn generate_with(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        hook: Option<Arc<dyn HttpHook>>,
    ) -> Result<LLMResponse, AIError> {
        self.generate_opts(
            request,
            cancel,
            StreamOptions {
                http: hook,
                web_socket: None,
            },
        )
        .await
    }

    /// [`Client::generate`] with [`StreamOptions`].
    pub async fn generate_opts(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        options: StreamOptions,
    ) -> Result<LLMResponse, AIError> {
        let label = route_label(&request);
        let mut stream = self.stream_opts(request, cancel, options).await?;
        let mut state = ResponseState::new();
        while let Some(item) = stream.next().await {
            state.reduce(item?);
        }
        state.complete().ok_or_else(|| {
            AIError::incomplete_stream(&label, "The provider response ended unexpectedly.")
        })
    }

    /// `Text.text` (2.5.1): run one call and return the answer text. An
    /// answer cut off by the output limit or a content filter fails with
    /// [`AIError::answer_cut_off`] carrying the partial text.
    pub async fn text(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
    ) -> Result<String, AIError> {
        self.text_opts(request, cancel, StreamOptions::default())
            .await
    }

    /// [`Client::text`] with per-call [`StreamOptions`].
    pub async fn text_opts(
        &self,
        request: LLMRequest,
        cancel: CancellationToken,
        options: StreamOptions,
    ) -> Result<String, AIError> {
        let max_tokens = request.generation.as_ref().and_then(|g| g.max_tokens);
        let response = self.generate_opts(request, cancel, options).await?;
        let answer = response.text();
        let finish = &response.finish_reason;
        let limit = match max_tokens {
            Some(n) => format!(" (maxTokens {n})"),
            None => String::new(),
        };
        match finish.normalized {
            oc_schema::types::FinishReason::Length => Err(AIError::answer_cut_off(
                format!("The model stopped at its output limit before finishing{limit}"),
                crate::error::CutOffStop::OutputLimit,
                answer,
                finish.raw.clone(),
                finish.explanation.clone(),
                max_tokens,
            )),
            oc_schema::types::FinishReason::ContentFilter => Err(AIError::answer_cut_off(
                format!(
                    "A content filter stopped the model before it finished{}",
                    finish
                        .explanation
                        .as_ref()
                        .map(|detail| format!(": {detail}"))
                        .unwrap_or_default()
                ),
                crate::error::CutOffStop::ContentFilter,
                answer,
                finish.raw.clone(),
                finish.explanation.clone(),
                None,
            )),
            _ => Ok(answer),
        }
    }
}

/// Per-call options (`StreamOptions`).
#[derive(Clone, Default)]
pub struct StreamOptions {
    /// `session.http.*` middleware around every HTTP request of the call (incl. a WebSocket fallback).
    pub http: Option<Arc<dyn HttpHook>>,
    /// The executor that carries the call over a route's WebSocket channel.
    pub web_socket: Option<Arc<dyn ChannelExecutor>>,
}

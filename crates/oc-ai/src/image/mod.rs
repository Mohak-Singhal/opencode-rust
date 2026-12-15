//! Image generation (`packages/ai/src/image.ts`, `image-client.ts`, `media-model.ts`).
//!
//! An [`ImageModel`] carries its route: one protocol (`openai-images`, `google-images`, ...) composed with an
//! endpoint, auth and deployment headers. [`generate`] runs the inline request, [`stream`] emits OpenAI image
//! progress, and queued routes can use [`start`], [`resume`], [`status`], [`result`] and [`cancel`].

pub mod alibaba;
pub mod cloudflare;
pub mod google;
pub mod input;
pub mod meta;
pub mod minimax;
pub mod openai;
pub mod sizing;
pub mod xai;
pub mod zai;

use crate::error::AIError;
use crate::json::Object;
use crate::media::MediaAsset;
use crate::route::auth::Auth;
use crate::route::media::{
    Deployment, Identity, MediaBody, MediaEndpoint, MediaPath, MediaResponse,
};
use crate::types::HttpOptions;
use futures::Stream;
use indexmap::IndexMap;
use serde_json::Value;
use std::pin::Pin;
use std::sync::Arc;

/// `MediaUsage` of kind `tokens` (`tokenUsage`); the other kinds have no image protocol that reports them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenUsage {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub total: Option<f64>,
    pub details: Option<Object>,
}

/// `tokenUsage(counts)`: a usage without any count is no usage.
pub fn token_usage(
    input: Option<f64>,
    output: Option<f64>,
    total: Option<f64>,
    details: Option<Object>,
) -> Option<TokenUsage> {
    if input.is_none() && output.is_none() && total.is_none() {
        return None;
    }
    Some(TokenUsage {
        input,
        output,
        total,
        details,
    })
}

/// `Image.Request` after `Image.request(...)`.
#[derive(Clone)]
pub struct ImageRequest {
    pub model: ImageModel,
    pub prompt: String,
    /// Edit sources or style/subject references, in order.
    pub images: Vec<MediaAsset>,
    pub n: Option<i64>,
    pub aspect: Option<String>,
    /// Size tier: `1K` is about as many pixels as 1024x1024 at the requested aspect, `2K` as 2048x2048.
    pub resolution: Option<String>,
    pub provider_options: Option<Object>,
    pub http: Option<HttpOptions>,
}

impl ImageRequest {
    pub fn new(model: ImageModel, prompt: impl Into<String>) -> Self {
        Self {
            model,
            prompt: prompt.into(),
            images: vec![],
            n: None,
            aspect: None,
            resolution: None,
            provider_options: None,
            http: None,
        }
    }
    /// A string provider option (`providerOptions.<key>` when it is a string).
    pub fn option_str(&self, key: &str) -> Option<&str> {
        self.provider_options.as_ref()?.get(key)?.as_str()
    }
    pub fn option(&self, key: &str) -> Option<&Value> {
        self.provider_options.as_ref()?.get(key)
    }
}

/// `Image.Response`.
#[derive(Debug, Clone, Default)]
pub struct ImageResponse {
    pub images: Vec<MediaAsset>,
    pub usage: Option<TokenUsage>,
    pub provider_metadata: Option<Object>,
}

/// An event from an image stream. Partial images are emitted as soon as each SSE frame arrives.
#[derive(Debug, Clone)]
pub enum ImageStreamEvent {
    Partial {
        index: usize,
        image: MediaAsset,
    },
    Image {
        index: usize,
        image: MediaAsset,
    },
    Finish {
        usage: Option<TokenUsage>,
        provider_metadata: Option<Object>,
    },
}

pub type ImageStream = Pin<Box<dyn Stream<Item = Result<ImageStreamEvent, AIError>> + Send>>;

#[derive(Clone)]
pub struct ImageJob {
    pub id: String,
    pub generation: crate::generation::Generation<ImageResponse>,
}

/// One image protocol: how a request becomes its body and how a response becomes an [`ImageResponse`]
/// (`MediaProtocol.Inline`; the streamed OpenAI protocol answers `generate` with one document).
pub trait ImageProtocol: Send + Sync {
    fn identity(&self) -> &Identity;
    /// Common request fields this protocol cannot lower; the route rejects them before `body` runs.
    fn unsupported(&self) -> &'static [&'static str] {
        &[]
    }
    fn body(&self, request: &ImageRequest) -> Result<MediaBody, AIError>;
    fn decode(
        &self,
        response: &MediaResponse,
        request: &ImageRequest,
        body: &MediaBody,
    ) -> Result<ImageResponse, AIError>;
}

/// Provider-specific job operations for a queued image protocol. The job token is the serializable public ID.
pub trait QueuedImageProtocol: Send + Sync {
    fn identity(&self) -> &Identity;
    fn start_body(&self, request: &ImageRequest) -> Result<MediaBody, AIError>;
    fn decode_start(
        &self,
        response: &MediaResponse,
    ) -> Result<(String, crate::generation::Snapshot), AIError>;
    fn status_path(&self, id: &str) -> String;
    fn decode_status(
        &self,
        response: &MediaResponse,
        id: &str,
    ) -> Result<crate::generation::Snapshot, AIError>;
    fn result_path(&self, id: &str) -> String {
        self.status_path(id)
    }
    fn decode_result(
        &self,
        response: &MediaResponse,
        request: &ImageRequest,
    ) -> Result<ImageResponse, AIError>;
    fn cancel_path(&self, _id: &str) -> Option<String> {
        None
    }
    fn cancel_method(&self) -> &'static str {
        "DELETE"
    }
}

/// A protocol composed with one deployment (`MediaRoute.inline` / `stream` via `composeRoute`).
pub struct ImageRoute {
    pub protocol: Arc<dyn ImageProtocol>,
    /// `route.protocol.provider`: the protocol's own, or the host a factory attributes models to.
    pub provider: String,
    pub endpoint: MediaEndpoint<ImageRequest>,
    pub auth: Arc<dyn Auth>,
    /// Deployment headers applied before transport authentication.
    pub headers: Option<IndexMap<String, String>>,
    /// Present only when the protocol exposes queued generation operations.
    pub queued: Option<Arc<dyn QueuedImageProtocol>>,
}

/// `ImageModel`: ids, the configured route and deployment overlays.
#[derive(Clone)]
pub struct ImageModel {
    pub id: String,
    pub provider: String,
    pub route: Arc<ImageRoute>,
    pub http: Option<HttpOptions>,
    /// Defaults under each request's `providerOptions`.
    pub provider_options: Option<Object>,
}

impl std::fmt::Debug for ImageModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageModel")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("route", &self.route.protocol.identity().id)
            .finish()
    }
}

/// `MediaModel.RouteInput`: a protocol plus its canonical base URL and start path.
pub struct RouteInput {
    pub protocol: Arc<dyn ImageProtocol>,
    /// Overrides the protocol's provider (an OpenAI-compatible host).
    pub provider: Option<String>,
    pub path: MediaPath<ImageRequest>,
    pub base_url: Option<String>,
    /// Headers the protocol requires on every call; deployment headers win.
    pub headers: Option<IndexMap<String, String>>,
}

impl ImageModel {
    /// `ImageModel.fromRoute(route, input)`.
    pub fn from_route(
        route: RouteInput,
        id: &str,
        deployment: &Deployment,
        provider_options: Option<Object>,
    ) -> Self {
        let provider = route
            .provider
            .clone()
            .unwrap_or_else(|| route.protocol.identity().provider.clone());
        let headers = match (&route.headers, &deployment.headers) {
            (None, None) => None,
            (a, b) => {
                let mut merged = a.clone().unwrap_or_default();
                for (k, v) in b.iter().flatten() {
                    merged.insert(k.clone(), v.clone());
                }
                Some(merged)
            }
        };
        let endpoint = MediaEndpoint {
            base_url: deployment.base_url.clone().or(route.base_url.clone()),
            path: route.path,
            query: IndexMap::new(),
        };
        Self {
            id: id.to_string(),
            provider: provider.clone(),
            route: Arc::new(ImageRoute {
                protocol: route.protocol,
                provider,
                endpoint,
                auth: deployment.auth.clone(),
                headers,
                queued: None,
            }),
            http: deployment.http.clone(),
            provider_options,
        }
    }

    /// Construct a model whose provider route supports queued jobs.
    pub fn from_queued_route(
        route: RouteInput,
        id: &str,
        deployment: &Deployment,
        provider_options: Option<Object>,
        queued: Arc<dyn QueuedImageProtocol>,
    ) -> Self {
        let mut model = Self::from_route(route, id, deployment, provider_options);
        Arc::get_mut(&mut model.route)
            .expect("new image route is uniquely owned")
            .queued = Some(queued);
        model
    }
}

mod generate;

pub use generate::{
    body, cancel, generate, materialize, resolve, result, resume, start, status, stream,
};

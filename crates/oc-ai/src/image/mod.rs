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
use crate::json::{Object, merge_records};
use crate::media::MediaAsset;
use crate::route::auth::Auth;
use crate::route::media::{
    self, Deployment, Identity, MediaBody, MediaEndpoint, MediaPath, MediaResponse,
};
use crate::types::HttpOptions;
use futures::{Stream, StreamExt};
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

fn present(request: &ImageRequest, fields: &[&str]) -> Vec<&'static str> {
    let mut out = vec![];
    for field in fields {
        let set = match *field {
            "images" => !request.images.is_empty(),
            "n" => request.n.is_some(),
            "aspect" => request.aspect.is_some(),
            "resolution" => request.resolution.is_some(),
            _ => false,
        };
        if set {
            out.push(match *field {
                "images" => "images",
                "n" => "n",
                "aspect" => "aspect",
                _ => "resolution",
            });
        }
    }
    out
}

/// The request as the protocol sees it: route and model HTTP overlays merged under the request's own, and the
/// model's provider options under the request's.
pub fn resolve(request: &ImageRequest) -> ImageRequest {
    let route_http = request
        .model
        .route
        .headers
        .clone()
        .map(HttpOptions::headers);
    let http = HttpOptions::merge(&[
        route_http.as_ref(),
        request.model.http.as_ref(),
        request.http.as_ref(),
    ]);
    let provider_options = merge_records(&[
        request.model.provider_options.as_ref(),
        request.provider_options.as_ref(),
    ]);
    ImageRequest {
        http,
        provider_options,
        ..request.clone()
    }
}

/// The body the route would send for this request (tests and wire fixtures).
pub fn body(request: &ImageRequest) -> Result<MediaBody, AIError> {
    let route = &request.model.route;
    let identity = route.protocol.identity();
    media::reject_unsupported(
        &identity.id,
        &route.provider,
        &present(request, route.protocol.unsupported()),
    )?;
    route.protocol.body(&resolve(request))
}

/// `Image.generate`: the inline call (`MediaRoute.generate`).
pub async fn generate(
    client: &reqwest::Client,
    request: ImageRequest,
) -> Result<ImageResponse, AIError> {
    let route = request.model.route.clone();
    let identity = route.protocol.identity();
    media::reject_unsupported(
        &identity.id,
        &route.provider,
        &present(&request, route.protocol.unsupported()),
    )?;
    let resolved = resolve(&request);
    let body = route.protocol.body(&resolved)?;
    let response = media::submit(
        client,
        &route.endpoint,
        route.auth.as_ref(),
        resolved.http.as_ref(),
        &resolved,
        &body,
    )
    .await?;
    route.protocol.decode(&response, &resolved, &body)
}

/// Stream OpenAI Images partial and completed images as the provider emits them.
/// Compatible OpenAI image routes share the same protocol identity and can use this operation.
pub async fn stream(
    client: &reqwest::Client,
    request: ImageRequest,
) -> Result<ImageStream, AIError> {
    let route = request.model.route.clone();
    let identity = route.protocol.identity();
    if identity.id != "openai-images" {
        return Err(identity.unsupported(
            "image.stream",
            "This image route does not support streaming",
        ));
    }
    if request.n.is_some_and(|n| n > 1) {
        return Err(identity.unsupported(
            "image.stream",
            "Image streaming returns one image; use generate for multiple images",
        ));
    }
    let resolved = resolve(&request);
    let mut body = route.protocol.body(&resolved)?;
    match &mut body {
        MediaBody::Json { value, .. } => {
            value.insert("stream".into(), Value::Bool(true));
            value.insert(
                "partial_images".into(),
                resolved
                    .option("partialImages")
                    .cloned()
                    .unwrap_or(Value::from(2)),
            );
        }
        MediaBody::Multipart(form) => {
            form.append("stream", "true");
            let partial = resolved
                .option("partialImages")
                .and_then(Value::as_i64)
                .unwrap_or(2);
            form.append("partial_images", partial.to_string());
        }
        MediaBody::Binary { .. } => {
            return Err(identity.unsupported(
                "image.stream",
                "This image route does not support streaming binary requests",
            ));
        }
    }
    let call = media::prepare(
        &route.endpoint,
        route.auth.as_ref(),
        resolved.http.as_ref(),
        &resolved,
        &body,
    )
    .await?;
    let response = media::execute_stream(client, &call).await?;
    let frames = response.body;
    let http = response.http;
    let identity = identity.clone();
    let provider = resolved.model.provider.clone();
    let output = async_stream::try_stream! {
        let mut framer = crate::route::framing::Framer::new(&crate::route::Framing::Sse);
        let mut count = 0usize;
        let mut latest_usage = None;
        let mut format = None::<String>;
        let mut size = None::<String>;
        let mut quality = None::<String>;
        let mut background = None::<String>;
        futures::pin_mut!(frames);
        while let Some(chunk) = frames.next().await {
            let chunk = chunk?;
            for frame in framer.push(&chunk)? {
                let crate::route::framing::Frame::Text(raw) = frame else { continue };
                let event: Value = serde_json::from_str(&raw).map_err(|error| identity.frame_error("Invalid OpenAI image stream event", Some(raw.clone())).with_cause(error))?;
                let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "error" {
                    let message = event.pointer("/error/message").and_then(Value::as_str).unwrap_or("Image stream failed");
                    Err(identity.frame_error(message, Some(raw.clone())))?;
                }
                if !kind.ends_with("partial_image") && !kind.ends_with("completed") { continue; }
                let encoded = event.get("b64_json").and_then(Value::as_str)
                    .ok_or_else(|| identity.frame_error("Image stream event has no b64_json", Some(raw.clone())))?;
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)
                    .map_err(|error| identity.frame_error("Image stream returned invalid base64", Some(raw.clone())).with_cause(error))?;
                let image_format = event.get("output_format").and_then(Value::as_str).unwrap_or("png").to_string();
                let image = MediaAsset::bytes(bytes, Some(&format!("image/{image_format}")));
                let event_size = event.get("size").and_then(Value::as_str).map(str::to_string);
                let info = event_size.as_deref().and_then(|s| s.split_once('x')).and_then(|(w,h)| Some((w.parse::<f64>().ok()?,h.parse::<f64>().ok()?)));
                let image = if let Some((width,height)) = info {
                    let mut image = image;
                    image.info = Some(crate::media::MediaInfo { width: Some(width), height: Some(height), format: Some(image_format.clone()), ..Default::default() });
                    image
                } else { image };
                if kind.ends_with("partial_image") {
                    let index = event.get("partial_image_index").and_then(Value::as_u64).unwrap_or(count as u64) as usize;
                    yield ImageStreamEvent::Partial { index, image };
                } else {
                    let index = count;
                    count += 1;
                    format = Some(image_format);
                    size = event_size;
                    quality = event.get("quality").and_then(Value::as_str).map(str::to_string);
                    background = event.get("background").and_then(Value::as_str).map(str::to_string);
                    if let Some(usage) = event.get("usage").and_then(Value::as_object) {
                        latest_usage = token_usage(
                            usage.get("input_tokens").and_then(Value::as_f64),
                            usage.get("output_tokens").and_then(Value::as_f64),
                            usage.get("total_tokens").and_then(Value::as_f64),
                            Some(usage.clone()),
                        );
                    }
                    yield ImageStreamEvent::Image { index, image };
                }
            }
        }
        for frame in framer.finish()? {
            let crate::route::framing::Frame::Text(raw) = frame else { continue };
            let event: Value = serde_json::from_str(&raw).map_err(|error| identity.frame_error("Invalid OpenAI image stream event", Some(raw.clone())).with_cause(error))?;
            if event.get("type").and_then(Value::as_str).is_some_and(|kind| kind.ends_with("completed")) {
                let encoded = event.get("b64_json").and_then(Value::as_str)
                    .ok_or_else(|| identity.frame_error("Image stream event has no b64_json", Some(raw.clone())))?;
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|error| identity.frame_error("Image stream returned invalid base64", Some(raw.clone())).with_cause(error))?;
                let image = MediaAsset::bytes(bytes, Some(&format!("image/{}", event.get("output_format").and_then(Value::as_str).unwrap_or("png"))));
                yield ImageStreamEvent::Image { index: count, image };
                count += 1;
            }
        }
        if count == 0 { Err(identity.frame_error("Image stream completed without an image", Some(String::new())).with_http(Some(http.clone())))?; }
        let mut metadata = Object::new();
        metadata.insert("outputFormat".into(), format.map(Value::String).unwrap_or(Value::Null));
        metadata.insert("size".into(), size.map(Value::String).unwrap_or(Value::Null));
        metadata.insert("quality".into(), quality.map(Value::String).unwrap_or(Value::Null));
        metadata.insert("background".into(), background.map(Value::String).unwrap_or(Value::Null));
        let mut providers = Object::new();
        providers.insert(provider, Value::Object(metadata));
        yield ImageStreamEvent::Finish { usage: latest_usage, provider_metadata: Some(providers) };
    }.boxed();
    Ok(output)
}

struct QueuedRuntime {
    client: reqwest::Client,
    route: Arc<ImageRoute>,
    protocol: Arc<dyn QueuedImageProtocol>,
    request: ImageRequest,
}

#[async_trait::async_trait]
impl crate::generation::GenerationRoute<ImageResponse> for QueuedRuntime {
    async fn status(&self, token: &Value) -> Result<crate::generation::Snapshot, AIError> {
        let id = token
            .as_str()
            .ok_or_else(|| AIError::invalid_request("Image job token must be a string"))?;
        let response = queued_call(
            &self.client,
            &self.route,
            &self.request,
            "GET",
            &self.protocol.status_path(id),
            None,
        )
        .await?;
        self.protocol.decode_status(&response, id)
    }

    async fn result(&self, token: &Value) -> Result<ImageResponse, AIError> {
        let id = token
            .as_str()
            .ok_or_else(|| AIError::invalid_request("Image job token must be a string"))?;
        let response = queued_call(
            &self.client,
            &self.route,
            &self.request,
            "GET",
            &self.protocol.result_path(id),
            None,
        )
        .await?;
        self.protocol.decode_result(&response, &self.request)
    }

    async fn cancel(&self, token: &Value) -> Result<(), AIError> {
        let id = token
            .as_str()
            .ok_or_else(|| AIError::invalid_request("Image job token must be a string"))?;
        let Some(path) = self.protocol.cancel_path(id) else {
            return Err(self.protocol.identity().unsupported(
                "image.cancel",
                "This queued image provider does not support cancellation",
            ));
        };
        queued_call(
            &self.client,
            &self.route,
            &self.request,
            self.protocol.cancel_method(),
            &path,
            None,
        )
        .await?;
        Ok(())
    }
}

async fn queued_call(
    client: &reqwest::Client,
    route: &ImageRoute,
    request: &ImageRequest,
    method: &str,
    path: &str,
    body: Option<&MediaBody>,
) -> Result<MediaResponse, AIError> {
    if method == "POST" {
        let body = body.ok_or_else(|| {
            AIError::invalid_request("Queued image start requires a request body")
        })?;
        let call = media::prepare(
            &route.endpoint,
            route.auth.as_ref(),
            request.http.as_ref(),
            request,
            body,
        )
        .await?;
        return media::execute(client, &call).await;
    }
    let base = route
        .endpoint
        .base_url
        .as_deref()
        .unwrap_or("")
        .trim_end_matches('/');
    let mut url = url::Url::parse(&format!("{base}{path}"))
        .map_err(|error| AIError::invalid_request(format!("Invalid queued image URL: {error}")))?;
    crate::route::set_query(&mut url, &route.endpoint.query);
    if let Some(query) = request.http.as_ref().and_then(|http| http.query.as_ref()) {
        crate::route::set_query(&mut url, query);
    }
    let mut headers = route
        .headers
        .as_ref()
        .map(crate::route::normalize_headers)
        .unwrap_or_default();
    if let Some(overrides) = request.http.as_ref().and_then(|http| http.headers.as_ref()) {
        for (key, value) in crate::route::normalize_headers(overrides) {
            headers.insert(key, value);
        }
    }
    let url = url.to_string();
    headers = crate::route::auth::apply(
        route.auth.as_ref(),
        crate::route::auth::AuthInput {
            method,
            url: &url,
            body: "",
            headers,
        },
    )
    .await?;
    let call = media::MediaCall {
        method: method.into(),
        url,
        headers,
        body: None,
        tls: request.http.as_ref().and_then(|http| http.tls.clone()),
        timeouts: crate::route::transport::Timeouts::from_http(request.http.as_ref()),
    };
    media::execute(client, &call).await
}

/// Submit to a queued image route. Inline and streaming models return a typed unsupported-operation error.
pub async fn start(client: &reqwest::Client, request: ImageRequest) -> Result<ImageJob, AIError> {
    let route = request.model.route.clone();
    let protocol = route.queued.clone().ok_or_else(|| {
        route
            .protocol
            .identity()
            .unsupported("image.start", "This image route is not queued")
    })?;
    let resolved = resolve(&request);
    let body = protocol.start_body(&resolved)?;
    let response = queued_call(client, &route, &resolved, "POST", "", Some(&body)).await?;
    let (id, snapshot) = protocol.decode_start(&response)?;
    let runtime: Arc<dyn crate::generation::GenerationRoute<ImageResponse>> =
        Arc::new(QueuedRuntime {
            client: client.clone(),
            route,
            protocol,
            request: resolved,
        });
    let generation =
        crate::generation::Generation::new(runtime, Value::String(id.clone()), snapshot);
    Ok(ImageJob { id, generation })
}

/// Attach to a queued image job from its saved provider ID.
pub fn resume(
    client: &reqwest::Client,
    model: ImageModel,
    id: impl Into<String>,
) -> Result<crate::generation::Generation<ImageResponse>, AIError> {
    let route = model.route.clone();
    let protocol = route.queued.clone().ok_or_else(|| {
        route
            .protocol
            .identity()
            .unsupported("image.resume", "This image route is not queued")
    })?;
    let request = resolve(&ImageRequest::new(model, ""));
    let id = id.into();
    let runtime: Arc<dyn crate::generation::GenerationRoute<ImageResponse>> =
        Arc::new(QueuedRuntime {
            client: client.clone(),
            route,
            protocol,
            request,
        });
    let snapshot = crate::generation::Snapshot {
        id: id.clone(),
        status: crate::generation::Status::Running,
        reason: None,
        progress: None,
    };
    Ok(crate::generation::Generation::new(
        runtime,
        Value::String(id),
        snapshot,
    ))
}

pub async fn status(
    client: &reqwest::Client,
    model: ImageModel,
    id: impl Into<String>,
) -> Result<crate::generation::Snapshot, AIError> {
    resume(client, model, id)?
        .refresh()
        .await
        .map(|generation| generation.snapshot)
}

pub async fn result(
    client: &reqwest::Client,
    model: ImageModel,
    id: impl Into<String>,
) -> Result<ImageResponse, AIError> {
    resume(client, model, id)?.result().await
}

pub async fn cancel(
    client: &reqwest::Client,
    model: ImageModel,
    id: impl Into<String>,
) -> Result<(), AIError> {
    resume(client, model, id)?.cancel().await
}

/// `asset.materialize()` + `base64()`: an output image as inline base64 with its media type. URL results are
/// downloaded, and the type of a downloaded image comes from its bytes when the URL didn't declare it.
pub async fn materialize(
    client: &reqwest::Client,
    asset: &MediaAsset,
) -> Result<(String, String), AIError> {
    use crate::media::MediaSource;
    use base64::Engine;
    match &asset.source {
        MediaSource::Base64 { data, media_type } => Ok((data.clone(), media_type.clone())),
        MediaSource::Bytes { data, media_type } => Ok((
            base64::engine::general_purpose::STANDARD.encode(data),
            media_type.clone(),
        )),
        MediaSource::Url {
            url, media_type, ..
        } => {
            let data = media::download(client, url, None).await?;
            let materialized = MediaAsset::bytes(data, media_type.as_deref());
            let mime = materialized.media_type();
            let MediaSource::Bytes { data, .. } = materialized.source else {
                unreachable!()
            };
            Ok((base64::engine::general_purpose::STANDARD.encode(data), mime))
        }
        MediaSource::Ref { provider, id, .. } => Err(AIError::invalid_request(format!(
            "Cannot materialize provider ref {provider}:{id}"
        ))),
    }
}

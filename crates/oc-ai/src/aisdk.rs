//! AI SDK bridge route (`packages/core/src/aisdk.ts`): models whose package is an `aisdk:` npm
//! AI SDK provider without a native implementation.
//!
//! The provider package runs in a JS runtime behind [`AiSdkBridge`] (opencode-rs: the oc-plugin Bun
//! sidecar, which also runs the `aisdk.sdk` / `aisdk.language` plugin hooks and constructs the
//! `LanguageModelV3`). This module owns everything upstream does on the server side of that object:
//!
//! - the route (`modelFromLanguage`): id `ai-sdk:<package>`, metadata key, defaults;
//! - request lowering to `LanguageModelV3CallOptions` (`callOptions`, `prompt`, ...), the body of
//!   the compiled request;
//! - raising `LanguageModelV3StreamPart`s to [`LLMEvent`]s (`streamLanguage`, `streamPartEvents`);
//! - error classification of thrown/streamed AI SDK errors (`llmError`), from the error shape the
//!   bridge reports.
//!
//! Binary media crosses the bridge as `{"$bytes": "<base64>"}` (a `Uint8Array`) and URL media as
//! `{"$url": "..."}` (a `URL`); base64 sources stay plain strings, as upstream passes them.

use crate::catalog::types::{ModelInfo, merge_overlay, package_name};
use crate::client::LLMStream;
use crate::error::{
    AIError, ErrorKind, HttpContext, ProviderFailure, TransportOperation, TransportType,
    classify_provider_failure, rate_limit_details, retry_after_ms,
};
use crate::json::{Object, encode, num};
use crate::media::{MediaAsset, MediaSource};
use crate::protocols::shared::{
    flatten_tool_request, parse_tool_input, tool_file_media, unsupported_content,
    wrap_system_update,
};
use crate::protocols::{Protocol, Step, StreamParser};
use crate::route::framing::{Frame, Framing};
use crate::route::transport::HttpHook;
use crate::route::{Endpoint, LanguageModel, PreparedStream, Route};
use crate::types::{
    ContentPart, FinishReason, FinishReasonDetails, HttpOptions, LLMEvent, LLMRequest, Message,
    ModelDefaults, ProviderMetadata, Role, ToolChoiceType, ToolContent, ToolDefinition,
    ToolResultPart, ToolResultValue, Usage,
};
use base64::Engine;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

mod errors;
mod lower;
mod stream;

pub use errors::error_from_shape;
use errors::*;
use lower::*;
pub use lower::{call_options, prompt};
use stream::*;

/// `ProviderShared.parseToolInput("aisdk", ...)` route label.
const ROUTE: &str = "aisdk";

// ---------------------------------------------------------------------------------------------
// Bridge
// ---------------------------------------------------------------------------------------------

/// A failure reported by the bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeError {
    /// An error the provider threw from `doStream` (`operation` `request`) or streamed / threw
    /// while reading (`read`), described by the error shape (see [`error_from_shape`]).
    Provider {
        operation: TransportOperation,
        shape: Value,
    },
    /// The bridge itself failed (the JS runtime is unavailable or died).
    Host(String),
}

/// One `doStream` call.
pub struct StreamCall {
    /// `RuntimeInfo`: the effective catalog model (`Model.Info` with provider settings merged).
    pub model: Value,
    /// `LanguageModelV3CallOptions` (wire form).
    pub options: Value,
    /// `session.http.*` hooks around the SDK's `fetch` (upstream `StreamOptions.http`).
    pub hook: Option<Arc<dyn HttpHook>>,
    /// Cancelling aborts the call (`abortSignal`).
    pub cancel: CancellationToken,
}

/// The stream parts of one `doStream` call, in order. Ends after the last part; a failure ends it.
pub type PartStream = BoxStream<'static, Result<Value, BridgeError>>;

/// The JS side of the bridge (`AISDK.Service` in upstream; the oc-plugin sidecar in opencode-rs).
pub trait AiSdkBridge: Send + Sync {
    /// `AISDK.language(model)`: run the `aisdk.sdk` / `aisdk.language` hooks and construct the
    /// language model (cached by the bridge). `Err` carries the cause message upstream reports
    /// in `ModelInitializationError.detail`, or `None` when the cause had none.
    fn load(&self, model: Value) -> BoxFuture<'static, Result<(), Option<String>>>;
    /// `language.doStream(options)`.
    fn stream(&self, call: StreamCall) -> BoxFuture<'static, Result<PartStream, BridgeError>>;
}

// ---------------------------------------------------------------------------------------------
// Route (`modelFromLanguage`)
// ---------------------------------------------------------------------------------------------

/// `providerOptionKey(packageName, providerID)`.
pub fn provider_option_key(package: &str, provider_id: &str) -> String {
    match package {
        "@ai-sdk/google" => "google".into(),
        "@ai-sdk/google-vertex" => "vertex".into(),
        "@ai-sdk/google-vertex/anthropic" => "anthropic".into(),
        "@ai-sdk/amazon-bedrock" => "bedrock".into(),
        "@ai-sdk/amazon-bedrock/mantle" => "openai".into(),
        "@ai-sdk/azure" => "azure".into(),
        "@jerome-benoit/sap-ai-provider-v2" => "sap-ai".into(),
        "@ai-sdk/openai-compatible" => provider_id
            .split('.')
            .next()
            .unwrap_or_default()
            .to_string(),
        "@openrouter/ai-sdk-provider" => "openrouter".into(),
        "ai-gateway-provider" => "openaiCompatible".into(),
        _ => match package.strip_prefix("@ai-sdk/") {
            Some(rest) => rest.to_string(),
            None => provider_id.to_string(),
        },
    }
}

/// `requestSettings`: the provider options (`Provider.nativeSettings`) minus the keys that configure the SDK
/// provider when it is created, not each request.
fn request_settings(settings: Option<&Object>) -> Option<Object> {
    const DROP: &[&str] = &["accessToken", "apiKey", "authToken", "baseURL", "fetch"];
    let settings = crate::catalog::types::native_settings(settings?);
    let out: Object = settings
        .into_iter()
        .filter(|(k, _)| !DROP.contains(&k.as_str()))
        .collect();
    if out.is_empty() { None } else { Some(out) }
}

/// `mapBodyToProviderOptions`: (request provider options, extra body).
fn map_body_to_provider_options(
    model: &ModelInfo,
    package: &str,
) -> (Option<Object>, Option<Object>) {
    let settings = request_settings(model.settings.as_ref());
    let pro = model
        .body
        .as_ref()
        .and_then(|b| b.get("reasoning"))
        .and_then(Value::as_object)
        .and_then(|r| r.get("mode"))
        .and_then(Value::as_str)
        == Some("pro");
    let force = [
        "@ai-sdk/openai",
        "@ai-sdk/azure",
        "@ai-sdk/amazon-bedrock/mantle",
    ]
    .contains(&package)
        && (pro
            || settings
                .as_ref()
                .is_some_and(|s| s.get("reasoningEffort").is_some_and(|v| !v.is_null()))
            || settings
                .as_ref()
                .is_some_and(|s| s.get("reasoningSummary").is_some_and(|v| !v.is_null())));
    let normalized = if force {
        let mut patch = Object::new();
        patch.insert("forceReasoning".into(), Value::Bool(true));
        merge_overlay(settings.as_ref(), Some(&patch))
    } else {
        settings
    };
    if !pro {
        return (normalized, model.body.clone());
    }
    let mut body = model.body.clone().unwrap_or_default();
    body.shift_remove("reasoning");
    let mut patch = Object::new();
    patch.insert("reasoningMode".into(), json!("pro"));
    (
        merge_overlay(normalized.as_ref(), Some(&patch)),
        if body.is_empty() { None } else { Some(body) },
    )
}

/// `AISDK.model(info)` without the load: the runtime model routed through `bridge`. `info` is the
/// `RuntimeInfo` (provider settings already merged, credential settings applied).
pub fn language_model(info: &ModelInfo, bridge: Arc<dyn AiSdkBridge>) -> LanguageModel {
    let package = package_name(info.package.as_deref().unwrap_or_default());
    let (settings, body) = map_body_to_provider_options(info, &package);
    let provider_id = info
        .canonical
        .clone()
        .unwrap_or_else(|| info.provider_id.clone());
    let option_key = provider_option_key(&package, &provider_id);
    let headers: Option<IndexMap<String, String>> = info
        .headers
        .as_ref()
        .map(|h| h.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    let http = if body.is_none() && headers.is_none() {
        None
    } else {
        Some(HttpOptions {
            body: body.clone(),
            headers: headers.clone(),
            ..Default::default()
        })
    };
    let model_id = info.model_id.clone();
    let protocol = Arc::new(AiSdkProtocol {
        package: package.clone(),
        model_id: model_id.clone(),
        option_key: option_key.clone(),
    });
    let mut route = Route::new(
        &format!("ai-sdk:{package}"),
        protocol,
        Endpoint::new(Some("https://ai-sdk.local"), "/"),
        Framing::Document,
    )
    .initial_provider(&provider_id, Some(&option_key));
    // The route literal's defaults are used as given (no header normalization).
    route.defaults = ModelDefaults {
        generation: None,
        provider_options: settings,
        http,
    };
    route.stream = Some(Arc::new(AiSdkStream {
        bridge,
        info: serde_json::to_value(info).unwrap_or(Value::Null),
    }));
    LanguageModel {
        id: model_id,
        provider: provider_id,
        route: Arc::new(route),
        defaults: None,
        compatibility: info.compatibility.clone(),
    }
}

/// The bridge and runtime info behind an AI SDK route, for the eager load at resolution.
pub fn bridge_of(model: &LanguageModel) -> Option<(Arc<dyn AiSdkBridge>, Value)> {
    let stream = model.route.stream.as_ref()?;
    let stream = stream.as_any().downcast_ref::<AiSdkStream>()?;
    Some((stream.bridge.clone(), stream.info.clone()))
}

#[cfg(test)]
mod tests;

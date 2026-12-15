//! `oc-ai`: provider-neutral LLM client for the opencode Rust port (port of `packages/ai` plus the
//! provider/catalog/credential parts of `packages/core`). See `README.md`.

pub mod aisdk;
pub mod client;
pub mod compile;
pub mod decision;
pub mod error;
pub mod generation;
pub mod image;
pub mod js_date;
pub mod json;
pub mod media;
pub mod protocols;
pub mod realtime;
pub mod response;
pub mod route;
pub mod speech;
pub mod tool_updates;
pub mod transcription;
pub mod types;
pub mod video;

pub use client::{Client, Compiled, LLMStream, StreamDriver, StreamOptions};
pub use error::{
    AIError, CutOffStop, ErrorKind, HttpContext, ProviderConfigurationError, ProviderError,
    TimeoutScope,
};
pub use media::{MediaAsset, MediaSource};
pub use response::{LLMResponse, ResponseState};
pub use route::{Endpoint, LanguageModel, Route};
pub use tokio_util::sync::CancellationToken;
pub use types::*;
pub mod catalog;
pub mod credentials;
pub mod modalities;
pub mod providers;
pub mod retry;
#[doc(hidden)]
pub mod testing;

#[cfg(test)]
mod error_media_limit_tests;

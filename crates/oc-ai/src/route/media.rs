//! Media routes (`packages/ai/src/route/media.ts`, `route/media-protocol.ts`): the transport plumbing every
//! image and decision protocol shares. A route composes a protocol with an endpoint, auth and deployment
//! headers; it merges the HTTP and provider options, renders the URL and query, encodes JSON, multipart or
//! binary bodies, applies auth and hands the response back to the protocol.
//!
//! Inline routes buffer their result; `execute_stream` also exposes successful response chunks incrementally.

use indexmap::IndexMap;

mod body;
mod endpoint;
mod executor;
mod protocol;
mod reference;
mod request;

pub use body::{FormData, FormPart, MediaBody};
pub use endpoint::{Deployment, MediaEndpoint, MediaPath};
pub use executor::{download, download_with, execute, execute_stream};
pub use protocol::{
    Failure, Identity, MediaResponse, MediaStreamResponse, invalid_request, reject_unsupported,
};
pub use reference::{
    MediaReference, inline_required, media_reference, require_inline, total_tokens,
};
pub use request::{MediaCall, prepare, submit};

/// `MediaProtocol.Query`: array values become repeated parameters (`keyterm=a&keyterm=b`).
pub type Query = IndexMap<String, Vec<String>>;

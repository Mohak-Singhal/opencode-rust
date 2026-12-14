//! Plugin hooks around model requests (`core/src/session/model-request.ts` `prepare`):
//! `session.context` / `session.compaction` / `session.generate` / `session.title` shape the
//! request, `session.model.request` may change the base URL and headers, and
//! `session.http.request` / `session.http.response` wrap the HTTP exchange.

use std::collections::HashMap;
use std::sync::Arc;

use oc_ai::route::transport::HttpHook;
use oc_schema::types::ModelRef;
use serde_json::Value;

mod builtin;
mod http;
mod request;
mod shape;
mod ws;

pub use builtin::has_retry_hook;
pub use http::http_hooks;
pub use request::{model_request, resolve_model, retry};
pub use shape::shape;
pub use ws::ws_hooks;

/// What a request flow is (`SessionRequestKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Compaction,
    Generate,
    Title,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Primary => "primary",
            Kind::Compaction => "compaction",
            Kind::Generate => "generate",
            Kind::Title => "title",
        }
    }

    fn hook(self) -> &'static str {
        match self {
            Kind::Primary => "session.context",
            Kind::Compaction => "session.compaction",
            Kind::Generate => "session.generate",
            Kind::Title => "session.title",
        }
    }
}

/// Result of [`shape`].
#[derive(Default)]
pub struct Shaped {
    /// Advertised tool name → registered tool name, after hooks renamed or removed tools; `None`
    /// when no hook ran (every advertised name is its own).
    pub tools: Option<HashMap<String, String>>,
    /// `result` set by a compaction/title hook: the model call is skipped.
    pub result: Option<String>,
    /// The `session.http.*` middleware (`StreamOptions.http`), when a plugin registered either hook.
    pub http: Option<Arc<dyn HttpHook>>,
}

impl std::fmt::Debug for Shaped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shaped")
            .field("tools", &self.tools)
            .field("result", &self.result)
            .field("http", &self.http.is_some())
            .finish()
    }
}

/// `Model.Ref` as upstream passes it to hooks (`{id, providerID, variant?}`).
fn model_json(model: &ModelRef) -> Value {
    serde_json::to_value(model).unwrap_or(Value::Null)
}

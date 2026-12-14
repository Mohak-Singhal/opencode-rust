//! JSON-RPC client over a [`Transport`] — the parts of the SDK `Protocol`/`Client` classes that
//! upstream relies on: request/response correlation with timeouts and cancellation, the legacy
//! `initialize` handshake, `2026-07-28` era negotiation (`server/discover` probe, `_meta`
//! envelope, `subscriptions/listen`, `input_required` auto-fulfilment), server-initiated
//! requests (`ping`, `roots/list`, `elicitation/create`), list-changed notifications and
//! paginated listing.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::{Mutex, RwLock};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::config::Protocol as ProtocolSetting;
use crate::error::McpError;
use crate::transport::{Transport, TransportEvent};
use crate::types::ClientInfo;

mod handshake;
mod inbound;
mod listing;
mod request;

#[cfg(test)]
use handshake::{Verdict, classify_result, classify_rpc};

/// `LATEST_PROTOCOL_VERSION` — what the legacy handshake offers.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// `SUPPORTED_PROTOCOL_VERSIONS` (legacy era).
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
/// First (and only) modern revision.
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";
/// SDK `DEFAULT_REQUEST_TIMEOUT_MSEC`.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_LIST_MAX_PAGES: usize = 64;
const INPUT_REQUIRED_MAX_ROUNDS: usize = 10;
const REQUEST_STATE_ONLY_LEG_PACING: Duration = Duration::from_millis(250);

pub const PROTOCOL_VERSION_META_KEY: &str = "io.modelcontextprotocol/protocolVersion";
pub const CLIENT_INFO_META_KEY: &str = "io.modelcontextprotocol/clientInfo";
pub const CLIENT_CAPABILITIES_META_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
pub const SERVER_INFO_META_KEY: &str = "io.modelcontextprotocol/serverInfo";
pub const SUBSCRIPTION_ID_META_KEY: &str = "io.modelcontextprotocol/subscriptionId";

pub fn is_modern(version: &str) -> bool {
    version >= MODERN_PROTOCOL_VERSION
}

/// Handles server elicitation requests (core turns them into Location-scoped forms owned by the
/// `"global"` session).
#[async_trait]
pub trait ElicitationHandler: Send + Sync {
    /// `elicitation/create`: `params` is the request params with `mode` defaulted to `"form"`.
    /// Returns an `ElicitResult` (`{action: "accept"|"decline"|"cancel", content?}`).
    async fn create(
        &self,
        server: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> Result<Value, String>;
    /// Legacy `notifications/elicitation/complete` for a URL-mode elicitation.
    async fn complete(&self, server: &str, elicitation_id: &str);
}

/// Options for a single request.
#[derive(Clone, Default)]
pub struct RequestOptions {
    pub timeout: Option<Duration>,
    pub cancel: Option<CancellationToken>,
    /// Request progress notifications (`onprogress`): adds `_meta.progressToken`.
    pub progress: bool,
    /// Answers the elicitations this request causes instead of the connection's handler (`PerRequest.elicitation`),
    /// for a connection that serves several callers. 2026-07-28 only: there the server asks for input in the
    /// result of the request that needs it.
    pub elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// Called with the JSON-RPC id before the request is sent (the SDK's `onRequestId`), so notifications that name
    /// the request can be routed before it settles.
    pub on_request_id: Option<Arc<dyn Fn(i64) + Send + Sync>>,
}

/// MCP Events (SEP-3415), a draft extension: the capability key a client declares and a server offers.
pub const EVENTS_EXTENSION: &str = "io.modelcontextprotocol/events";
/// MCP Skills (SEP-2640), opt-in capability extension.
pub const SKILLS_EXTENSION: &str = "io.modelcontextprotocol/skills";

/// A `notifications/events/*` notification, routed to the stream its `_meta` subscription id names.
#[derive(Debug, Clone, PartialEq)]
pub enum EventNotification {
    Active {
        cursor: Option<String>,
        truncated: bool,
    },
    Event {
        event_id: String,
        name: String,
        timestamp: String,
        data: Value,
        cursor: Option<String>,
    },
    Heartbeat {
        cursor: Option<String>,
    },
    Error {
        error: Value,
    },
    Terminated {
        error: Value,
    },
}

type Callback = Arc<dyn Fn() + Send + Sync>;
type ErrorCallback = dyn Fn(&McpError) + Send + Sync;

#[derive(Default)]
struct Callbacks {
    on_error: Option<Arc<ErrorCallback>>,
    on_close: Option<Callback>,
    tools: Option<Callback>,
    prompts: Option<Callback>,
    resources: Option<Callback>,
}

pub struct ClientConfig {
    pub server: String,
    pub client_info: ClientInfo,
    pub negotiation: Option<ProtocolSetting>,
    pub elicitation: Option<Arc<dyn ElicitationHandler>>,
    /// `file://` URI of the Location directory returned from `roots/list`.
    pub root_uri: String,
    /// `roots: false`: declares no roots and leaves `roots/list` unanswered, for a connection no one directory owns.
    pub without_roots: bool,
    /// Declares MCP Events (`extensions: {"io.modelcontextprotocol/events": {}}`) and routes its notifications.
    pub events: bool,
    /// Declares MCP Skills (SEP-2640) to servers that publish skills through resources.
    pub skills: bool,
}

enum Pending {
    Response(oneshot::Sender<Value>),
}

pub struct Client {
    transport: Arc<dyn Transport>,
    config: ClientConfig,
    capabilities: Value,
    next_id: AtomicI64,
    pending: Mutex<HashMap<String, Pending>>,
    handlers: Mutex<HashMap<String, CancellationToken>>,
    progress: Mutex<std::collections::HashSet<i64>>,
    connected: AtomicBool,
    server_capabilities: RwLock<Option<Value>>,
    server_info: RwLock<Option<Value>>,
    instructions: RwLock<Option<String>>,
    negotiated: RwLock<Option<String>>,
    callbacks: RwLock<Callbacks>,
    list_changed: RwLock<(bool, bool, bool, bool)>,
    event_list_generation: AtomicU64,
    listen: Mutex<Option<(String, Option<oneshot::Sender<()>>)>>,
    /// Open event streams, by the JSON-RPC id of their `events/stream` request.
    event_streams: Mutex<HashMap<String, mpsc::UnboundedSender<EventNotification>>>,
}

impl Client {
    /// Creates the client and starts dispatching transport events from `events`.
    pub fn new(
        transport: Arc<dyn Transport>,
        mut events: mpsc::UnboundedReceiver<TransportEvent>,
        config: ClientConfig,
    ) -> Arc<Self> {
        let mut capabilities = Map::new();
        if config.elicitation.is_some() {
            // Spec-shaped capability: the client no longer fills schema defaults into accepted content.
            capabilities.insert("elicitation".into(), json!({"form": {}, "url": {}}));
        }
        // Legacy era only: roots are deprecated as of 2026-07-28 and modern servers cannot request them. Some legacy
        // servers refuse to run without one.
        if !config.without_roots {
            capabilities.insert("roots".into(), json!({}));
        }
        if config.events {
            capabilities.insert("extensions".into(), json!({ EVENTS_EXTENSION: {} }));
        }
        if config.skills {
            capabilities
                .entry("extensions")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .expect("extensions capability is an object")
                .insert(SKILLS_EXTENSION.into(), json!({}));
        }
        let client = Arc::new(Self {
            transport,
            config,
            capabilities: Value::Object(capabilities),
            next_id: AtomicI64::new(0),
            pending: Mutex::new(HashMap::new()),
            handlers: Mutex::new(HashMap::new()),
            progress: Mutex::new(Default::default()),
            connected: AtomicBool::new(true),
            server_capabilities: RwLock::new(None),
            server_info: RwLock::new(None),
            instructions: RwLock::new(None),
            negotiated: RwLock::new(None),
            callbacks: RwLock::new(Callbacks::default()),
            list_changed: RwLock::new((false, false, false, false)),
            event_list_generation: AtomicU64::new(0),
            listen: Mutex::new(None),
            event_streams: Mutex::new(HashMap::new()),
        });
        let weak = Arc::downgrade(&client);
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let Some(client) = weak.upgrade() else { break };
                match event {
                    TransportEvent::Message(message) => client.on_message(message),
                    TransportEvent::Error(error) => client.on_error(&error),
                    TransportEvent::Closed => client.on_close(),
                }
            }
        });
        client
    }

    pub fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    pub fn server_capabilities(&self) -> Option<Value> {
        self.server_capabilities.read().clone()
    }

    pub fn event_list_generation(&self) -> u64 {
        self.event_list_generation.load(Ordering::Relaxed)
    }

    pub fn server_info(&self) -> Option<Value> {
        self.server_info.read().clone()
    }

    pub fn instructions(&self) -> Option<String> {
        self.instructions.read().clone()
    }

    pub fn negotiated_protocol_version(&self) -> Option<String> {
        self.negotiated.read().clone()
    }

    /// `getProtocolEra() === "modern"`.
    pub fn is_modern(&self) -> bool {
        self.negotiated.read().as_deref().is_some_and(is_modern)
    }

    pub fn set_on_error(&self, f: impl Fn(&McpError) + Send + Sync + 'static) {
        self.callbacks.write().on_error = Some(Arc::new(f));
    }
    pub fn clear_on_error(&self) {
        self.callbacks.write().on_error = None;
    }
    pub fn set_on_close(&self, f: impl Fn() + Send + Sync + 'static) {
        self.callbacks.write().on_close = Some(Arc::new(f));
    }
    pub fn set_on_tools_changed(&self, f: impl Fn() + Send + Sync + 'static) {
        self.callbacks.write().tools = Some(Arc::new(f));
    }
    pub fn set_on_prompts_changed(&self, f: impl Fn() + Send + Sync + 'static) {
        self.callbacks.write().prompts = Some(Arc::new(f));
    }
    pub fn set_on_resources_changed(&self, f: impl Fn() + Send + Sync + 'static) {
        self.callbacks.write().resources = Some(Arc::new(f));
    }
}

#[cfg(test)]
mod tests;

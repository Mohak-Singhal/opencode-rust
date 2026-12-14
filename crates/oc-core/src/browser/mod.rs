//! The built-in `opencode.browser` plugin (`packages/plugin-browser`, 2.2): the desktop app's browser
//! attaches to a session over the `experimental.browser` RPC, and the `browser.*` Code Mode tools drive
//! it through a command/result round trip.
//!
//! - `connection.ts` → [`Browsers`], the driver of `machine.ts` → [`machine`] (2.2.7): one attachment per
//!   session and location. `attach` stays pending for the attachment's lifetime and answers `closed` or
//!   `replaced`; while it is attached the session carries exactly one set of `allow` rules for the browser
//!   tools and the `browser` skill, which every agent denies (`location::browser_denies`). The grant is
//!   written before the desktop hears `attached`, and detaching removes every such rule. `state` stores the
//!   desktop's tab inventory, `command` hands out a pending request, `result` completes it. Control events
//!   (`rpc.experimental.browser.control`) announce the attachment, each request ID and cancellations;
//!   arguments and results never go on the event feed.
//! - `tools.ts` → [`tools`]: the 45 operations of `Browser.Operations` as Code Mode tools, with the
//!   definitions upstream's tool runtime exports (`assets/browser/schemas.json`, regenerated with
//!   `scripts/browser-schemas.ts`), URL normalization, result validation and capture export.
//! - `files.ts` → [`files`], `tunnel.ts` → [`tunnel`] (TCP relays for the desktop's proxy).
//!
//! `proxy.ts` is the desktop's own HTTP/CONNECT listener in front of the tunnels; the server never loads it.

mod codec;
mod failure;
mod handle;
mod instances;
mod requests;
mod tunnel_serve;

use crate::bus::Bus;
use crate::session::Sessions;
use parking_lot::Mutex;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[cfg(test)]
use self::codec::control_for_features;
#[cfg(test)]
use self::codec::encode_command;
pub(crate) use self::codec::input_issue;
pub use self::failure::{BrowserResult, RpcFailure};
use self::handle::Instance;
use self::requests::access;

pub mod egress;
pub mod files;
pub mod gateway;
pub mod machine;
pub mod schema;
pub mod stream_mux;
pub mod stream_wire;
pub mod tools;
pub mod tunnel;

pub const PLUGIN_ID: &str = "opencode.browser";
pub const RPC_ID: &str = "experimental.browser";
/// The control event's bus type (`rpc.<id>.<event>`).
pub const CONTROL: &str = "rpc.experimental.browser.control";
pub const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;
pub const TUNNEL_CHUNK_BYTES: usize = 64 * 1024;
const VERSION: u64 = 4;
/// How long a browser request waits for the desktop's result.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The generated schemas: every operation's definition and every RPC method's input.
pub(crate) static SCHEMAS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../assets/browser/schemas.json"))
        .expect("browser schemas parse")
});

/// The JSON Schema document (definitions under `$defs`) of an RPC method's input, for the server's
/// Effect-compatible input check (`oc_server::validate::schema_issue`).
pub fn input_schema(method: &str) -> Option<&'static Value> {
    SCHEMAS["rpc"].get(method)
}

/// The browser attachments of every location.
/// Schema validator handed to browser RPC calls.
pub type SchemaCheck = dyn Fn(&Value, &Value) -> Option<String> + Sync;

pub struct Browsers {
    bus: Bus,
    sessions: Sessions,
    tunnel_gateway: Arc<gateway::Gateway>,
    instances: Mutex<HashMap<String, Arc<Instance>>>,
    timeout: Mutex<Duration>,
    watching: std::sync::Once,
}

impl Browsers {
    pub fn new(bus: Bus, version: &str) -> Arc<Browsers> {
        Arc::new(Browsers {
            sessions: Sessions::new(bus.clone(), version.to_string()),
            bus,
            tunnel_gateway: Arc::new(gateway::Gateway::default()),
            instances: Mutex::new(HashMap::new()),
            timeout: Mutex::new(REQUEST_TIMEOUT),
            watching: std::sync::Once::new(),
        })
    }

    /// Overrides the 60-second request timeout (tests).
    pub fn set_timeout(&self, timeout: Duration) {
        *self.timeout.lock() = timeout;
    }
}

#[cfg(test)]
mod tests;

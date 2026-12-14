//! The built-in Claude Agent provider (`opencode.provider.claude-agent`,
//! `packages/core/src/plugin/provider/claude-agent/`): OpenCode sessions run through the local
//! Claude Code (`claude`) over its stdio protocol, with OpenCode's tools offered as an in-process
//! MCP server.
//!
//! - **Integration** `claude-agent` with the external `claude-login` method; the login itself
//!   belongs to `claude auth login`.
//! - **Status** per location (`checking` → `missing` | `failed` | `ready`), from the login probe
//!   (on plugin start without a saved model list, and on every `credential.switched` for the
//!   integration) and from every chat process's own `initialize`. It sets the connection's
//!   `needs_auth` status and saves the model catalog (plugin KV `models`).
//! - **Provider** `claude-agent` (`aisdk:@opencode/claude-agent`, activation `auto`) with the saved
//!   models, priced from the account's API provider.
//! - **Requests**: [`bridge::ClaudeBridge`] serves the provider's `doStream` natively in front of the
//!   sidecar AI SDK bridge; the session registry ([`sessions`]) keeps one `claude` per session.
//! - **Request hooks** (`session.ts`, `instructions.ts`): see [`hooks`].
//! - **Transcripts** (`getSessionInfo`, `forkSession`, `getSessionMessages`, `deleteSession`): the
//!   real `@anthropic-ai/claude-agent-sdk` 0.3.301 file functions in the plugin sidecar.

pub mod accounts;
pub mod bridge;
pub mod convert;
pub mod hooks;
pub mod js;
pub mod probe;
pub mod process;
pub mod session;
pub mod sessions;
pub mod stream;
pub mod sync;
pub mod transcripts;
pub mod websearch;

use std::collections::BTreeMap;

use oc_ai::credentials::{ConnectionStatus, Integrations, Method};

use probe::ProbeResult;

mod agent;
mod catalog;
mod connection;
mod location;

pub use agent::ClaudeAgent;
pub use catalog::{Catalog, CatalogModel, ProviderPlugin, from_claude, price_source, to_model};
pub use connection::{config_dirs, connection_env};
pub use location::{Kv, Location};

pub const PLUGIN_ID: &str = "opencode.provider.claude-agent";
pub const PROVIDER_ID: &str = "claude-agent";
pub const PACKAGE: &str = "@opencode/claude-agent";
pub const METHOD_ID: &str = "claude-login";

/// `ClaudeStatus.State`.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Checking,
    Missing,
    Failed(String),
    Ready(ProbeResult),
}

/// `problem(state)`: the connection status a state shows.
pub fn problem(state: &State) -> Option<ConnectionStatus> {
    match state {
        State::Missing => Some(ConnectionStatus::needs_auth(
            "Claude Code is not installed. Install it, then run `claude auth login`.",
            Some("https://code.claude.com/docs/en/setup".into()),
        )),
        // The message already says what went wrong with Claude Code.
        State::Failed(message) => Some(ConnectionStatus::needs_auth(message.clone(), None)),
        State::Ready(probe) if !probe::is_logged_in(&probe.account) => {
            Some(ConnectionStatus::needs_auth(
                "Claude Code is not logged in. Run `claude auth login` in a terminal.",
                None,
            ))
        }
        _ => None,
    }
}

/// The integration transform (`ClaudeIntegration.register`).
pub fn register_integration(integrations: &Integrations) {
    integrations.update(PROVIDER_ID, |integration| {
        integration.name = "Claude Agent".into()
    });
    integrations.register_method(
        PROVIDER_ID,
        Method::External {
            id: METHOD_ID.into(),
            label: "Claude Code login (claude auth login)".into(),
            form: None,
        },
    );
}

/// The process environment (`process.env`), live.
pub fn process_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

#[cfg(test)]
mod tests;

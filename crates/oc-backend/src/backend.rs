//! The `oc_server::Backend` implementation for [`Engine`](crate::engine::Engine), one sub-trait per domain.
//!
//! Each `*_api` module implements one generated sub-trait (`SessionBackend`, `ExperimentalBackend`, ...)
//! as a thin protocol adapter: endpoints with more than a line or two of logic delegate to `*_inherent`
//! methods on `Engine` in the per-domain modules below.

mod artifact;
mod commands;
mod config;
mod credential;
mod diagnostics;
mod engine;
mod env_secret;
mod events;
mod experimental_api;
mod files;
mod form;
mod generate;
mod helpers;
mod integration;
mod integration_api;
mod location;
mod machine;
mod mcp;
mod mcp_app;
mod model;
mod permission;
mod persistent_pty;
mod plugin;
mod project;
mod pty;
mod remote_access;
mod rpc;
mod session;
mod session_api;
mod shell;
mod system_api;
mod terminal_api;
mod transport;
mod tunnel;
mod vcs;
mod websearch;
mod workspace_api;
mod worktree;

/// Not available until oc-core grows the service (documented in README).
fn unavailable(service: &str) -> oc_server::ApiError {
    oc_server::ApiError::service_unavailable(
        format!("{service} is not available in this server yet"),
        Some(service.to_string()),
    )
}

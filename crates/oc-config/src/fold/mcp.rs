//! MCP timeouts and server definitions.

use indexmap::IndexMap;

use crate::schema::{Entry, McpServer, McpTimeout};

use super::documents;

/// `mcp.timeout`: `Object.assign` of all documents' timeouts in order.
pub fn mcp_timeout(entries: &[Entry]) -> McpTimeout {
    let mut out = McpTimeout::default();
    for (_, info) in documents(entries) {
        if let Some(t) = info.mcp.as_ref().and_then(|m| m.timeout.as_ref()) {
            out.assign(t);
        }
    }
    out
}

/// MCP client timeout defaults (ms).
pub const MCP_DEFAULT_STARTUP_MS: u64 = 30_000;
pub const MCP_DEFAULT_CATALOG_MS: u64 = 30_000;
pub const MCP_DEFAULT_EXECUTION_MS: u64 = 43_200_000;

/// `mcp.servers`: per name the last document's server replaces the whole entry; final timeout =
/// `{...globalTimeout, ...server.timeout}`. (Servers already registered by other plugins must not
/// be overwritten by the consumer.)
pub fn mcp_servers(entries: &[Entry]) -> IndexMap<String, McpServer> {
    let timeout = mcp_timeout(entries);
    let mut servers: IndexMap<String, McpServer> = IndexMap::new();
    for (_, info) in documents(entries) {
        for (name, server) in info.mcp.iter().flat_map(|m| m.servers.iter().flatten()) {
            servers.insert(name.clone(), server.clone());
        }
    }
    for server in servers.values_mut() {
        let mut merged = timeout.clone();
        if let Some(own) = server.timeout() {
            merged.assign(own);
        }
        server.set_timeout(Some(merged));
    }
    servers
}

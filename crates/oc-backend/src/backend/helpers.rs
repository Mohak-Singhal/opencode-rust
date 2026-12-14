//! Backend error mapping, URL shaping, and small service adapters.

use std::sync::Arc;

use oc_core::form::FormError;
use oc_server::ApiError;
use oc_server::generated::{
    LitIroh, LitOffline, LitOnline, LitUnpaired, LitWebsocket, MachineInfo, MachineStatus,
    MachineStatusOffline, MachineStatusOnline, MachineStatusUnpaired, MachineTransport,
    MachineTransportIroh, MachineTransportIrohRoute, MachineTransportIrohRoutePath,
    MachineTransportWebsocket,
};
use serde_json::{Value, json};

use crate::util::defect;

pub(super) fn machine_file_url(path: &str, ticket: Option<&str>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("path", path);
    if let Some(ticket) = ticket {
        query.append_pair("ticket", ticket);
    }
    format!("/api/experimental/machine/file/read?{}", query.finish())
}

/// An MCP server's OAuth login (`metadata.source == "mcp"`).
pub(super) fn is_mcp_integration(info: &oc_ai::credentials::integration::IntegrationInfo) -> bool {
    info.metadata
        .as_ref()
        .and_then(|m| m.get("source"))
        .and_then(Value::as_str)
        == Some("mcp")
}

/// Credential listings mark each integration's last credential (in list order) active.
pub(super) fn credential_entries(items: &[oc_ai::credentials::Credential]) -> Vec<Value> {
    let mut selected = std::collections::HashMap::new();
    for item in items {
        selected.insert(item.integration_id.clone(), item.id.clone());
    }
    items
        .iter()
        .map(|i| {
            json!({
                "id": i.id, "integrationID": i.integration_id, "label": i.label,
                "active": selected.get(&i.integration_id) == Some(&i.id), "value": i.value,
            })
        })
        .collect()
}

pub(super) fn integration_error(e: oc_ai::credentials::integration::IntegrationError) -> ApiError {
    ApiError::defect(e.to_string())
}

/// `Integration.AuthorizationError` → 400 `integration_authorization`.
pub(super) fn authorization_error(
    e: oc_ai::credentials::integration::IntegrationError,
) -> ApiError {
    use oc_ai::credentials::integration::IntegrationError as E;
    match e {
        E::Authorization(m) if !m.trim().is_empty() => {
            ApiError::invalid_request(m).with_kind("integration_authorization")
        }
        E::Defect(m) => ApiError::defect(m),
        _ => ApiError::invalid_request("Authentication failed")
            .with_kind("integration_authorization"),
    }
}

/// `PersistentPty.UnavailableError` → 503 `{service:"opencode-pty"}`; `NotFoundError` → 404.
pub(super) fn persistent_error(e: oc_persistent_pty::Error) -> ApiError {
    match e {
        oc_persistent_pty::Error::Unavailable(m) => {
            ApiError::service_unavailable(m, Some("opencode-pty".into()))
        }
        oc_persistent_pty::Error::NotFound(id) => ApiError::pty_not_found(id),
        oc_persistent_pty::Error::InvalidCwd { message, .. } => ApiError::invalid_request(message)
            .with_kind("invalid_cwd")
            .with_field("cwd"),
    }
}

/// `Worktree.Error` → 404 ProjectNotFoundError or 400 `WorktreeError{name, data}`.
pub(super) fn worktree_error(e: oc_core::worktree::WorktreeError) -> ApiError {
    use oc_core::worktree::WorktreeError as W;
    match e {
        W::ProjectNotFound(id) => ApiError::project_not_found(id),
        W::SourceDirectoryNotFound(d) => ApiError::worktree(
            format!(
                "Cannot create a worktree from {d}: it is not a checkout of this project that supports worktrees, such as a git repository"
            ),
            None,
        ),
        W::DestinationExists(d) => {
            ApiError::worktree(format!("Worktree destination already exists: {d}"), None)
        }
        W::InvalidDirectory(d) => {
            ApiError::worktree(format!("Invalid worktree directory: {d}"), None)
        }
        W::Git {
            message,
            force_required,
        } => ApiError::worktree(message, force_required),
        other => ApiError::worktree(other.to_string(), None),
    }
}

/// Input side of a location PTY attachment.
pub(super) struct PtyHandle(pub(super) Arc<oc_core::pty::Attachment>);

impl oc_server::PtyControl for PtyHandle {
    fn write(&self, data: &str) {
        self.0.write(data);
    }
    fn detach(&self) {
        self.0.detach();
    }
}

pub(super) fn pty_error(e: oc_core::pty::PtyError) -> ApiError {
    match e {
        oc_core::pty::PtyError::NotFound(id) | oc_core::pty::PtyError::Exited(id) => {
            ApiError::pty_not_found(id)
        }
        oc_core::pty::PtyError::Spawn(m) => ApiError::defect(m),
    }
}

pub(super) fn mcp_not_found(server: &str) -> ApiError {
    ApiError::mcp_server_not_found(server, format!("MCP server not found: {server}"))
}

pub(super) fn mcp_error(server: &str, e: oc_mcp::ManagerError) -> ApiError {
    match e {
        oc_mcp::ManagerError::NotFound(_) => mcp_not_found(server),
        other => ApiError::defect(other.to_string()),
    }
}

/// `Form.*` errors with upstream tags/messages.
pub(super) fn form_error(e: FormError) -> ApiError {
    match e {
        FormError::NotFound(id) => ApiError::form_not_found(id),
        FormError::AlreadySettled(id) => {
            let message = format!("Form already settled: {id}");
            ApiError::form_already_settled(id, message)
        }
        FormError::InvalidAnswer { id, message } => ApiError::form_invalid_answer(id, message),
        FormError::AlreadyExists(id) => {
            ApiError::conflict(format!("Form already exists: {id}"), Some(id))
        }
        FormError::InvalidForm(m) => ApiError::invalid_request(m).with_field("fields"),
    }
}

pub(super) fn attempt_not_found(integration: &str, attempt: &str, kind: &str) -> ApiError {
    ApiError::integration_attempt_not_found(
        integration,
        attempt,
        format!("{kind} attempt not found: {attempt}"),
    )
}

/// Package targets of an inventory (`plugin.check`/`plugin.update`), deduplicated in order.
pub(super) fn package_targets(inventory: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for plugin in inventory {
        if plugin.pointer("/source/type").and_then(Value::as_str) == Some("package")
            && let Some(t) = plugin.pointer("/source/target").and_then(Value::as_str)
            && !out.iter().any(|o| o == t)
        {
            out.push(t.to_string());
        }
    }
    out
}

/// `generateError` (server/src/handlers/generate.ts): `Generate.Error` as protocol errors.
pub(super) fn generate_error(error: oc_core::generate::GenerateError) -> ApiError {
    use oc_core::generate::GenerateError as G;
    match error {
        G::ModelNotFound {
            provider_id,
            model_id,
            message,
        } => ApiError::model_not_found(provider_id, model_id, message),
        G::UnsupportedModel {
            provider_id,
            model_id,
            capability,
            message,
        } => ApiError::unsupported_model(provider_id, model_id, capability, message),
        G::InvalidRequest { message, field } => {
            let e = ApiError::invalid_request(message);
            match field {
                Some(f) => e.with_field(f),
                None => e,
            }
        }
        G::ProviderRequest {
            provider_id,
            reason,
            message,
            status,
            retry_after_ms,
        } => ApiError::provider_request(provider_id, reason, message, status, retry_after_ms),
        G::Unavailable { message, service } => ApiError::service_unavailable(message, service),
    }
}

pub(super) fn map_machine_info(info: oc_core::machine::MachineInfo) -> MachineInfo {
    use oc_core::machine::{ConnectionKind, ConnectionPath};

    // 2.4.5 models the machine's state as one tagged union; this server keeps the same facts flat.
    let status = if !info.paired {
        MachineStatus::Unpaired(MachineStatusUnpaired {
            r#type: LitUnpaired,
        })
    } else if info.online {
        MachineStatus::Online(MachineStatusOnline {
            r#type: LitOnline,
            os: info.os.unwrap_or_default(),
            arch: info.arch.unwrap_or_default(),
            version: None,
            connection: info.connection.map(|c| match c.kind {
                ConnectionKind::Websocket => {
                    MachineTransport::Websocket(MachineTransportWebsocket {
                        r#type: LitWebsocket,
                    })
                }
                ConnectionKind::Iroh => MachineTransport::Iroh(MachineTransportIroh {
                    r#type: LitIroh,
                    // A route is a path and a round-trip time together; neither half stands alone.
                    route: c
                        .path
                        .zip(c.rtt)
                        .map(|(path, rtt)| MachineTransportIrohRoute {
                            path: match path {
                                ConnectionPath::Direct => MachineTransportIrohRoutePath::Direct,
                                ConnectionPath::Relayed => MachineTransportIrohRoutePath::Relayed,
                            },
                            rtt: rtt.into(),
                        }),
                }),
            }),
        })
    } else {
        MachineStatus::Offline(MachineStatusOffline { r#type: LitOffline })
    };
    MachineInfo {
        id: info.id,
        status,
    }
}

/// An `Artifact.*Error` as the routes report it (`mapCommon`).
pub(super) fn artifact_error(error: oc_core::artifact::Error) -> ApiError {
    use oc_core::artifact::Error as E;
    let message = error.message();
    match error {
        E::Disabled => ApiError::forbidden(message),
        E::NotFound(id) => ApiError::artifact_not_found(id, message),
        E::ProviderNotFound(id) => ApiError::provider_not_found_message(id, message),
        E::Invalid { field, .. } => {
            let e = ApiError::invalid_request(message).with_kind("artifact_invalid");
            match field {
                Some(f) => e.with_field(f),
                None => e,
            }
        }
        E::Provider { provider_id, .. } => {
            ApiError::service_unavailable(message, Some(provider_id))
        }
        E::SessionNotFound(id) => ApiError::session_not_found(id),
        E::FileMissing { path, .. } => ApiError::file_not_found_message(path, message),
        E::Defect(m) => defect(m),
    }
}

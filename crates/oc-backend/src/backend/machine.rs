//! Machine endpoints (`handlers/machine.ts`, gated behind the `experimental.machines` flag),
//! including machine-link sockets and remote machine file access.

use oc_core::machine::Reach;
use oc_server::generated::{
    ExperimentalMachineAddRequest, ExperimentalMachineFileListRequest,
    ExperimentalMachineFileReadRequest, ExperimentalMachineFileTicketRequest,
    ExperimentalMachineListRequest, ExperimentalMachineRemoveRequest,
    ExperimentalMachineUpdateRequest, MachineFileEntry, MachineFileEntryType, MachineFileTicket,
    MachineInfo, MachineInvite, MachineInviteReachItem, MachineInviteReachItemIroh,
    MachineNotFoundErrorEncoded, MachineReach, MachineUpdateMode, MachineUpdateResult,
    MachineUpdateState,
};
use oc_server::{ApiError, RequestContext};

use crate::engine::Engine;

use super::helpers::{machine_file_url, map_machine_info};
use super::transport::MachineLinkSessionImpl;

impl Engine {
    /// Restore the Iroh endpoint for enabled machines, including paired machines on startup.
    /// `None` means the Iroh endpoint is inactive; `Some(None)` advertises public relays and
    /// `Some(Some(...))` carries the explicitly configured relay set, including an empty direct-only set.
    pub async fn ensure_machine_iroh(&self) -> anyhow::Result<Option<Option<Vec<String>>>> {
        let directory = self.app.global.config.display().to_string();
        let Ok(location) = self.locations.get(&directory).await else {
            return Ok(None);
        };
        let enabled = oc_config::flag::resolve(
            &location.location.entries,
            oc_util::version::CHANNEL,
            std::env::var("OPENCODE_FLAGS").ok().as_deref(),
        )
        .get("machines")
        .is_some_and(|flag| flag.enabled);
        self.app.machines.set_enabled(enabled);
        if !enabled || self.app.machines.list().is_empty() {
            return Ok(None);
        }
        let relays = oc_config::fold::experimental(&location.location.entries)
            .and_then(|experimental| experimental.machine_relays.as_ref())
            .map(|relays| match relays {
                oc_config::schema::MachineRelays::Disabled(_) => Vec::new(),
                oc_config::schema::MachineRelays::Custom(urls) => urls.clone(),
            });
        self.app.machines.start_iroh(relays.clone()).await?;
        Ok(Some(relays))
    }

    pub(super) async fn experimental_machine_link_ws_inherent(
        &self,
        ctx: &RequestContext,
    ) -> Result<Box<dyn oc_server::MachineLinkSession>, ApiError> {
        if !self.machines_enabled(ctx).await? {
            return Err(ApiError::Empty(axum::http::StatusCode::NOT_FOUND));
        }
        Ok(Box::new(MachineLinkSessionImpl {
            machines: self.app.machines.clone(),
        }))
    }

    pub(super) async fn experimental_machine_list_inherent(
        &self,
        ctx: &RequestContext,
        _req: ExperimentalMachineListRequest,
    ) -> Result<Vec<MachineInfo>, ApiError> {
        self.require_machines(ctx).await?;
        let list = self
            .app
            .machines
            .list()
            .into_iter()
            .map(map_machine_info)
            .collect();
        Ok(list)
    }

    pub(super) async fn experimental_machine_add_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineAddRequest,
    ) -> Result<MachineInvite, ApiError> {
        use oc_core::machine::MachinesError;

        self.require_machines(ctx).await?;
        let mut reach: Vec<Reach> = req
            .body
            .reach
            .into_iter()
            .map(|r| Reach::Url { url: r.url })
            .collect();
        match self.app.machines.add(&req.body.name) {
            Ok(_) | Err(MachinesError::AlreadyExists { .. }) => {}
            Err(MachinesError::InvalidName { name }) => {
                return Err(ApiError::invalid_request(format!(
                    "Invalid machine name: {name}"
                )));
            }
            Err(err) => return Err(ApiError::defect(err.to_string())),
        }
        match self.ensure_machine_iroh().await {
            Ok(endpoint) => {
                if let Some(iroh) = iroh_reach(endpoint) {
                    reach.push(iroh);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Machines connect over WebSockets only: Iroh is unavailable")
            }
        }
        let invite = self
            .app
            .machines
            .invite(&req.body.name, reach, req.body.replace.unwrap_or(false))
            .map_err(|err| match err {
                MachinesError::AlreadyPaired { machine } => ApiError::conflict(
                    format!("Machine {machine} is already paired"),
                    Some(machine),
                ),
                MachinesError::NotFound { machine } => {
                    ApiError::typed(MachineNotFoundErrorEncoded {
                        tag: Default::default(),
                        message: format!("Machine not found: {machine}"),
                        machine,
                    })
                }
                other => ApiError::defect(other.to_string()),
            })?;
        Ok(MachineInvite {
            name: invite.name,
            join: invite.join,
            expires: invite.expires,
            reach: map_machine_invite_reach(invite.reach),
        })
    }

    pub(super) async fn experimental_machine_remove_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineRemoveRequest,
    ) -> Result<(), ApiError> {
        self.require_machines(ctx).await?;
        if !self.app.machines.remove(&req.name) {
            return Err(ApiError::typed(MachineNotFoundErrorEncoded {
                tag: Default::default(),
                message: format!("Machine not found: {}", req.name),
                machine: req.name,
            }));
        }
        Ok(())
    }

    pub(super) async fn experimental_machine_update_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineUpdateRequest,
    ) -> Result<MachineUpdateResult, ApiError> {
        use oc_core::machine::{MachineError, MachinesError, UpdateState};

        self.require_machines(ctx).await?;
        let mode = req.body.mode.map(|mode| match mode {
            MachineUpdateMode::Drain => oc_core::machine::UpdateMode::Drain,
            MachineUpdateMode::Force => oc_core::machine::UpdateMode::Force,
        });
        let machine = req.name.clone();
        let result = self
            .app
            .machines
            .update(&machine, req.body.version.clone(), mode)
            .await
            .map_err(|e| match e {
                MachinesError::NotFound { machine, .. } => crate::machine_files::machine_not_found(
                    &machine,
                    format!("No machine named {machine:?}."),
                ),
                MachinesError::Machine(e) => match e {
                    MachineError::InvalidVersion { version } => ApiError::invalid_request(format!(
                        "{version} is not a worker version. Use major.minor.patch, such as {}.",
                        oc_core::machine::WORKER_VERSION
                    ))
                    .with_kind("invalid_version")
                    .with_field("version"),
                    MachineError::NotSent { .. } => ApiError::service_unavailable(
                        format!(
                            "{machine} is offline; its worker updates once it reconnects and is asked again."
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::Unknown { .. } => ApiError::service_unavailable(
                        format!(
                            "Lost connection to {machine}; the update may or may not have started."
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::UpdateTimeout { .. } => ApiError::service_unavailable(
                        format!(
                            "{machine}'s worker did not answer the update within {} seconds.",
                            oc_core::machine::UPDATE_DEADLINE.as_secs()
                        ),
                        Some(machine.clone()),
                    ),
                    MachineError::UpdateFailed {
                        reason, detail, ..
                    } => ApiError::conflict(
                        format!(
                            "{machine}'s worker did not update: {}",
                            detail.unwrap_or(reason)
                        ),
                        Some(machine.clone()),
                    ),
                    other => ApiError::defect(other.to_string()),
                },
                other => ApiError::defect(other.to_string()),
            })?;
        Ok(MachineUpdateResult {
            machine,
            version: result.version,
            state: match result.state {
                UpdateState::Downloading => MachineUpdateState::Downloading,
                UpdateState::Draining => MachineUpdateState::Draining,
                UpdateState::Restarting => MachineUpdateState::Restarting,
                UpdateState::UpToDate => MachineUpdateState::UpToDate,
            },
            running_processes: result.running_processes.map(i64::from),
            active_forwards: result.active_forwards.map(i64::from),
        })
    }

    pub(super) async fn experimental_machine_file_ticket_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileTicketRequest,
    ) -> Result<MachineFileTicket, ApiError> {
        // Upstream `parse` gates on machines being enabled before validating the path.
        self.require_machines(ctx).await?;
        crate::machine_files::split(&req.path)
            .ok_or_else(|| crate::machine_files::not_a_machine_path(&req.path))?;
        let Some(ticket) = ctx.auth.issue_file_ticket(&req.path) else {
            return Ok(MachineFileTicket {
                url: machine_file_url(&req.path, None),
                expires: None,
            });
        };
        Ok(MachineFileTicket {
            url: machine_file_url(&req.path, Some(&ticket.ticket)),
            expires: Some(ticket.expires as i64),
        })
    }

    pub(super) async fn experimental_machine_file_read_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileReadRequest,
    ) -> Result<oc_server::MachineFile, ApiError> {
        if ctx.auth.required() {
            if let Some(ticket) = req.ticket.as_deref() {
                if !ctx.auth.verify_file_ticket(ticket, &req.path) {
                    return Err(ApiError::unauthorized(
                        "File ticket is invalid, expired or for another path",
                    ));
                }
            } else if !ctx.auth.authorized_request(&ctx.query, &ctx.headers) {
                return Err(ApiError::unauthorized("Authentication required"));
            }
        }
        // Upstream `parse` (via `locate`) gates on machines enabled before path validation.
        self.require_machines(ctx).await?;
        let located =
            crate::machine_files::locate(&self.app.machines, &self.app.workspaces, &req.path)
                .await?;
        let probe = located
            .driver
            .read(
                &located.absolute,
                Some(oc_core::environment::ReadRange {
                    offset: 0,
                    length: 1,
                }),
            )
            .await
            .map_err(|e| crate::machine_files::env_error(&located, &req.path, "File", e))?;
        let (info, bytes) = located
            .driver
            .read(&located.absolute, None)
            .await
            .map_err(|e| crate::machine_files::env_error(&located, &req.path, "File", e))?;
        if info.size != probe.0.size || info.mtime_ms != probe.0.mtime_ms {
            return Err(ApiError::defect(format!(
                "{} changed while it was read",
                req.path
            )));
        }
        let name = crate::machine_files::basename(&located.absolute);
        let mime = mime_guess::from_path(&name)
            .first_or_octet_stream()
            .to_string();
        Ok(oc_server::MachineFile {
            name,
            mime,
            bytes: bytes.into(),
            mtime_ms: (probe.0.mtime_ms > 0.0).then_some(probe.0.mtime_ms as i64),
        })
    }

    pub(super) async fn experimental_machine_file_list_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalMachineFileListRequest,
    ) -> Result<Vec<MachineFileEntry>, ApiError> {
        self.require_machines(ctx).await?;
        let located =
            crate::machine_files::locate(&self.app.machines, &self.app.workspaces, &req.path)
                .await?;
        let entries =
            located.driver.list(&located.absolute).await.map_err(|e| {
                crate::machine_files::env_error(&located, &req.path, "Directory", e)
            })?;
        let mut items: Vec<MachineFileEntry> = Vec::new();
        for entry in &entries {
            let Some(kind) = crate::machine_files::resolve_entry(&located, entry).await else {
                continue;
            };
            if !matches!(
                kind,
                oc_core::environment::FileType::File | oc_core::environment::FileType::Directory
            ) {
                continue;
            }
            let path = crate::machine_files::join(&located.absolute, &entry.name, located.windows);
            items.push(MachineFileEntry {
                path: crate::machine_files::resource(&located.environment, &path, located.windows),
                r#type: if kind == oc_core::environment::FileType::Directory {
                    MachineFileEntryType::Directory
                } else {
                    MachineFileEntryType::File
                },
            });
        }
        items.sort_by(|a, b| {
            let a_dir = a.r#type == MachineFileEntryType::Directory;
            let b_dir = b.r#type == MachineFileEntryType::Directory;
            b_dir.cmp(&a_dir).then_with(|| a.path.cmp(&b.path))
        });
        Ok(items)
    }
}

fn iroh_reach(endpoint_relays: Option<Option<Vec<String>>>) -> Option<Reach> {
    endpoint_relays.map(|relays| Reach::Iroh { relays })
}

fn map_machine_invite_reach(reach: Vec<Reach>) -> Vec<MachineInviteReachItem> {
    reach
        .into_iter()
        .map(|reach| match reach {
            Reach::Url { url } => MachineReach {
                r#type: Default::default(),
                url,
            }
            .into(),
            Reach::Iroh { relays } => MachineInviteReachItemIroh {
                r#type: Default::default(),
                relays,
            }
            .into(),
        })
        .collect()
}

#[cfg(test)]
mod iroh_invite_reach_tests {
    use super::*;

    #[test]
    fn endpoint_state_controls_whether_and_how_iroh_is_advertised() {
        assert_eq!(iroh_reach(None), None);
        assert_eq!(iroh_reach(Some(None)), Some(Reach::Iroh { relays: None }));
        assert_eq!(
            iroh_reach(Some(Some(vec![]))),
            Some(Reach::Iroh {
                relays: Some(vec![])
            })
        );
    }

    #[test]
    fn iroh_invite_reach_preserves_public_disabled_and_custom_relay_modes() {
        let cases = [
            (None, serde_json::json!({"type":"iroh"})),
            (Some(vec![]), serde_json::json!({"type":"iroh","relays":[]})),
            (
                Some(vec!["https://relay.example".to_string()]),
                serde_json::json!({"type":"iroh","relays":["https://relay.example"]}),
            ),
        ];
        for (relays, expected) in cases {
            let mapped = map_machine_invite_reach(vec![Reach::Iroh { relays }]);
            assert_eq!(
                serde_json::to_value(mapped).unwrap(),
                serde_json::json!([expected])
            );
        }
    }
}

//! Carrier serving, peer-link establishment, and machine copy/forward
//! operations (split from `machines` for size; a second `impl Machines`
//! block in a child module).

use std::sync::Arc;

use crate::machine::driver::{ConnectionInput, MachineDriver, MachineError, PeerCommand};
use crate::machine::frames::{Carrier, LinkError};
use crate::machine::link::{self, FixedKeys};

use super::{ForwardEntry, GrantCleanup, Machines, MachinesError, PEER_CLOSE_WAIT};

impl Machines {
    /// Serves a carrier (such as a WebSocket or direct transport) using Noise XX authentication.
    pub async fn serve_carrier(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
    ) -> Result<String, LinkError> {
        self.serve_carrier_inner(carrier, fixed, None).await
    }

    pub async fn serve_carrier_with_ready(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
        ready: tokio::sync::oneshot::Sender<()>,
    ) -> Result<String, LinkError> {
        self.serve_carrier_inner(carrier, fixed, Some(ready)).await
    }

    async fn serve_carrier_inner(
        self: &Arc<Self>,
        carrier: Arc<dyn Carrier>,
        fixed: FixedKeys,
        ready: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> Result<String, LinkError> {
        let identity = self.home_identity().map_err(|_| LinkError::Refused)?;
        let this = self.clone();
        let served = link::serve_with(
            carrier,
            &identity,
            move |peer| {
                let this = this.clone();
                async move {
                    if let Ok(id) = this.identify(&peer.key) {
                        return Ok(id);
                    }
                    if peer.has_secret
                        && let Ok(id) = this.join(&peer.secret, &peer.key)
                    {
                        return Ok(id);
                    }
                    Err(LinkError::Refused)
                }
            },
            fixed,
        )
        .await?;

        if let Some(ready) = ready {
            let _ = ready.send(());
        }
        let machine_id = served.machine.clone();
        let describe = served.carrier.describe();
        let _ = self
            .connect(
                &machine_id,
                ConnectionInput {
                    hello: served.hello,
                    peer_key: Some(served.peer_key),
                    describe,
                    send: served.send,
                    messages: served.messages,
                },
            )
            .await;
        Ok(machine_id)
    }

    fn paired(&self, id: &str) -> Result<(Arc<MachineDriver>, String), MachinesError> {
        let machine = self.get(id)?;
        let key = self
            .keys
            .lock()
            .get(id)
            .cloned()
            .ok_or_else(|| MachineError::PeerFailed {
                machine: id.to_string(),
                reason: "not paired".to_string(),
            })?;
        Ok((machine, key))
    }

    async fn ensure_peer_link(
        &self,
        from_id: &str,
        to_id: &str,
    ) -> Result<(String, Arc<MachineDriver>, Arc<MachineDriver>), MachinesError> {
        if from_id == to_id {
            return Err(MachineError::PeerFailed {
                machine: from_id.to_string(),
                reason: "both ends are on the same machine".to_string(),
            }
            .into());
        }
        let (from_drv, from_key) = self.paired(from_id)?;
        let (to_drv, to_key) = self.paired(to_id)?;
        let pair = if from_id < to_id {
            format!("{from_id} {to_id}")
        } else {
            format!("{to_id} {from_id}")
        };

        let _guard = self.linking.lock().await;
        let current = self.links.lock().get(&pair).cloned();
        if let Some(cur) = current.as_ref()
            && from_drv.links().contains(cur)
            && to_drv.links().contains(cur)
        {
            return Ok((cur.clone(), from_drv, to_drv));
        }
        if let Some(cur) = current {
            let _ = from_drv
                .peer(PeerCommand::Close { link: cur.clone() })
                .await;
            let _ = to_drv.peer(PeerCommand::Close { link: cur }).await;
            self.links.lock().remove(&pair);
        }

        let next = uuid::Uuid::new_v4().to_string();
        let (r1, r2) = tokio::join!(
            to_drv.peer(PeerCommand::Accept {
                link: next.clone(),
                key: from_key,
            }),
            from_drv.peer(PeerCommand::Connect {
                link: next.clone(),
                key: to_key,
            })
        );
        if let Err(err) = r1.and(r2) {
            let _ = from_drv
                .peer(PeerCommand::Close { link: next.clone() })
                .await;
            let _ = to_drv.peer(PeerCommand::Close { link: next }).await;
            return Err(err.into());
        }
        self.links.lock().insert(pair, next.clone());
        Ok((next, from_drv, to_drv))
    }

    pub async fn copy(
        &self,
        from_machine: &str,
        from_path: &str,
        to_machine: &str,
        to_path: &str,
    ) -> Result<(), MachinesError> {
        let (link_id, from_drv, to_drv) = self.ensure_peer_link(from_machine, to_machine).await?;
        let grant = Self::random_token();
        let mut cleanup = GrantCleanup::new(from_drv.clone(), to_drv.clone(), grant.clone());
        let (r_to, r_from) = tokio::join!(
            to_drv.peer(PeerCommand::Receive {
                link: link_id.clone(),
                token: grant.clone(),
                path: to_path.to_string(),
            }),
            from_drv.peer(PeerCommand::Send {
                link: link_id,
                token: grant.clone(),
                path: from_path.to_string(),
            })
        );
        if let Err(err) = r_to.and(r_from) {
            return Err(err.into());
        }
        cleanup.disarm();
        Ok(())
    }

    pub async fn forward(
        &self,
        from_machine: &str,
        from_port: u16,
        to_machine: &str,
        to_port: u16,
    ) -> Result<String, MachinesError> {
        let (link_id, from_drv, to_drv) = self.ensure_peer_link(from_machine, to_machine).await?;
        let grant = Self::random_token();
        let mut cleanup = GrantCleanup::new(from_drv.clone(), to_drv.clone(), grant.clone());
        to_drv
            .peer(PeerCommand::Allow {
                link: link_id.clone(),
                token: grant.clone(),
                port: to_port,
            })
            .await?;
        from_drv
            .peer(PeerCommand::Forward {
                link: link_id,
                token: grant.clone(),
                port: from_port,
            })
            .await?;
        let id = uuid::Uuid::new_v4().to_string();
        self.forwards.lock().insert(
            id.clone(),
            ForwardEntry {
                from: from_drv,
                to: to_drv,
                token: grant,
            },
        );
        cleanup.disarm();
        Ok(id)
    }

    pub async fn unforward(&self, id: &str) -> bool {
        let entry = self.forwards.lock().remove(id);
        let Some(entry) = entry else {
            return false;
        };
        let mut cleanup =
            GrantCleanup::new(entry.from.clone(), entry.to.clone(), entry.token.clone());
        let revoked = tokio::time::timeout(PEER_CLOSE_WAIT, async {
            tokio::join!(
                entry.from.peer(PeerCommand::Revoke {
                    token: entry.token.clone()
                }),
                entry.to.peer(PeerCommand::Revoke { token: entry.token }),
            )
        })
        .await;
        if revoked
            .as_ref()
            .is_ok_and(|(from, to)| from.is_ok() && to.is_ok())
        {
            cleanup.disarm();
        }
        true
    }
}

//! Remote worker machines (`packages/core/src/machine/`).

pub mod driver;
pub mod frames;
pub mod identity;
pub mod iroh;
pub mod join;
pub mod link;
pub mod machines;
pub mod noise;
pub mod outbox;
pub mod tools;
pub mod wire;
pub mod worker_client;

pub use driver::{MachineDriver, MachineError, PeerCommand, UPDATE_DEADLINE, UpdateResult};
pub use frames::{Carrier, ConnectionInfo, ConnectionKind, ConnectionPath, LinkError};
pub use identity::{IdentityKey, InvalidKey};
pub use join::{JoinValue, Reach};
pub use machines::{MachineInfo, MachineInvite, Machines, MachinesError, is_valid_machine_name};
pub use wire::{FromWorker, Hello, PROTOCOL, ToWorker, UpdateMode, UpdateState, WORKER_VERSION};
pub use worker_client::{
    ChannelCarrier, StdioFrameDecoder, dial, encode_stdio_frame, from_connection, from_stdio,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::{EnvironmentDriver, SpawnSpec};
    use crate::machine::link::{DialOptions, FixedKeys};
    use crate::machine::wire::OutputStream;

    #[tokio::test]
    async fn machines_end_to_end_invite_join_noise_link_fs_and_peer() {
        let dir = tempfile::tempdir().unwrap();
        let db = oc_storage::Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let mgr = Machines::new(db, dir.path());

        assert!(mgr.add("local").is_err());
        assert!(mgr.add("BadName").is_err());
        assert_eq!(mgr.add("alpha").unwrap(), "alpha");
        assert_eq!(mgr.add("beta").unwrap(), "beta");

        let invite = mgr
            .invite(
                "alpha",
                vec![Reach::Url {
                    url: "ws://127.0.0.1:4096".into(),
                }],
                false,
            )
            .unwrap();
        let decoded = join::decode(&invite.join).unwrap();
        assert_eq!(decoded.home, mgr.home_identity().unwrap().public_key);

        let worker_key = IdentityKey::generate();
        let (a_tx, a_rx) = tokio::sync::mpsc::unbounded_channel();
        let (b_tx, b_rx) = tokio::sync::mpsc::unbounded_channel();
        let c_home = ChannelCarrier::new(
            a_tx,
            b_rx,
            Some(ConnectionInfo {
                kind: ConnectionKind::Websocket,
                path: Some(ConnectionPath::Direct),
                rtt: Some(1.5),
            }),
        );
        let c_worker = ChannelCarrier::new(b_tx, a_rx, None);

        let mgr_srv = mgr.clone();
        let serve_task =
            tokio::spawn(async move { mgr_srv.serve_carrier(c_home, FixedKeys::default()).await });

        let mut worker = link::connect_worker_side(
            c_worker,
            DialOptions {
                home_public_key: decoded.home,
                identity: &worker_key,
                secret: Some(decoded.secret),
                fixed: FixedKeys::default(),
            },
        )
        .await
        .expect("worker dialed");
        assert_eq!(worker.machine, "alpha");

        worker
            .send
            .send(FromWorker::Hello {
                protocol: PROTOCOL,
                instance: "inst-a".into(),
                os: "linux".into(),
                arch: "x64".into(),
                home: "/home/alpha".into(),
                version: Some("0.2.0".into()),
                processes: vec![],
                links: vec![],
            })
            .unwrap();

        let worker_loop = tokio::spawn(async move {
            while let Some(msg) = worker.messages.recv().await {
                match msg {
                    ToWorker::Fs(call) => {
                        let _ = worker.send.send(FromWorker::Fs {
                            req: call.req,
                            ok: true,
                            result: Some(serde_json::json!({
                                "info": { "type": "file", "size": 5, "mtimeMs": 1.0 },
                                "bytes": "aGVsbG8="
                            })),
                            error: None,
                        });
                    }
                    ToWorker::Start { id, .. } => {
                        let _ = worker.send.send(FromWorker::Started {
                            id: id.clone(),
                            pid: 101,
                        });
                        let _ = worker.send.send(FromWorker::Output {
                            id: id.clone(),
                            stream: OutputStream::Stdout,
                            offset: 0,
                            data: b"ok\n".to_vec(),
                        });
                        let _ = worker.send.send(FromWorker::Exit {
                            id,
                            bytes: 3,
                            code: Some(0),
                            signal: None,
                        });
                    }
                    ToWorker::Release { .. } => {}
                    _ => {}
                }
            }
        });

        // Give serve_carrier a moment to register the connection.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let list = mgr.list();
        assert_eq!(list.len(), 2);
        assert!(list[0].online);
        assert!(list[0].paired);
        assert_eq!(mgr.home("alpha").unwrap(), "/home/alpha");

        let drv = mgr.get("alpha").unwrap();
        let (_, bytes) = drv.read("/etc/issue", None).await.unwrap();
        assert_eq!(bytes, b"hello");

        let out = drv
            .spawn(SpawnSpec {
                argv: vec!["sh".into(), "-c".into(), "echo ok".into()],
                cwd: "/home/alpha".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(out.stdout, b"ok\n");

        // `Machines.update`: the worker already runs the recommended version, so no request is sent.
        let current = mgr.update("alpha", None, None).await.unwrap();
        assert_eq!(current.version, "0.2.0");
        assert_eq!(current.state, wire::UpdateState::UpToDate);
        // A named version is always sent; a version that is not `major.minor.patch` never is.
        let err = mgr
            .update("alpha", Some("1.2".into()), None)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MachinesError::Machine(MachineError::InvalidVersion { .. })
        ));
        let err = mgr.update("nope", None, None).await.unwrap_err();
        assert!(matches!(err, MachinesError::NotFound { .. }));

        // Second invite/join failure cases
        assert!(mgr.invite("alpha", vec![], false).is_err());
        assert!(mgr.remove("alpha"));
        assert!(mgr.get("alpha").is_err());

        drop(worker_loop);
        serve_task.abort();
    }
}

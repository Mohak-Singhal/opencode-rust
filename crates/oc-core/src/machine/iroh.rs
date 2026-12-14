//! Iroh endpoint transport for machine links.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{RecvStream, SendStream};
use iroh::{Endpoint, RelayMode, SecretKey, endpoint::presets};
use tokio::sync::{Mutex, Semaphore};

use super::frames::{Carrier, ConnectionInfo, ConnectionKind, ConnectionPath, LinkError};
use super::{Machines, link};

const ALPN: &[u8] = b"opencode-link/1";
const MAX_HANDSHAKES: usize = 32;
const MAX_FRAME: usize = u16::MAX as usize;
const SEND_DEADLINE: Duration = Duration::from_secs(60);

struct IrohCarrier {
    send: Mutex<SendStream>,
    receive: Mutex<RecvStream>,
    held: Mutex<Vec<u8>>,
    _connection: iroh::endpoint::Connection,
    info: ConnectionInfo,
}

#[async_trait::async_trait]
impl Carrier for IrohCarrier {
    fn describe(&self) -> Option<ConnectionInfo> {
        Some(self.info.clone())
    }

    async fn send(&self, message: Vec<u8>) -> Result<(), LinkError> {
        if message.len() > MAX_FRAME {
            return Err(LinkError::Refused);
        }
        let mut framed = Vec::with_capacity(message.len() + 2);
        framed.extend_from_slice(&(message.len() as u16).to_be_bytes());
        framed.extend_from_slice(&message);
        tokio::time::timeout(SEND_DEADLINE, async {
            self.send
                .lock()
                .await
                .write_all(&framed)
                .await
                .map_err(|_| LinkError::Closed)
        })
        .await
        .map_err(|_| LinkError::Closed)?
    }

    async fn receive(&self) -> Result<Vec<u8>, LinkError> {
        let mut held = self.held.lock().await;
        let mut stream = self.receive.lock().await;
        loop {
            if held.len() >= 2 {
                let length = u16::from_be_bytes([held[0], held[1]]) as usize;
                if held.len() >= length + 2 {
                    let message = held[2..length + 2].to_vec();
                    held.drain(..length + 2);
                    return Ok(message);
                }
            }
            let chunk = stream
                .read_chunk(64 * 1024)
                .await
                .map_err(|_| LinkError::Closed)?
                .ok_or(LinkError::Closed)?;
            // One QUIC read may carry bytes from the following length-prefixed message too.
            if held.len().saturating_add(chunk.len()) > MAX_FRAME + 2 + 64 * 1024 {
                return Err(LinkError::Refused);
            }
            held.extend_from_slice(&chunk);
        }
    }
}

fn connection_info(connection: &iroh::endpoint::Connection) -> ConnectionInfo {
    let paths = connection.paths();
    let path = paths
        .iter()
        .find(|path| path.is_selected())
        .or_else(|| paths.iter().find(|path| !path.is_relay()))
        .or_else(|| paths.iter().next());
    ConnectionInfo {
        kind: ConnectionKind::Iroh,
        path: path.as_ref().map(|path| {
            if path.is_relay() {
                ConnectionPath::Relayed
            } else {
                ConnectionPath::Direct
            }
        }),
        rtt: path.as_ref().map(|path| path.rtt().as_secs_f64() * 1000.0),
    }
}

/// Bind the home endpoint using its stable machine identity and accept authenticated worker links.
pub async fn listen(
    machines: &Arc<Machines>,
    identity: &super::identity::IdentityKey,
    relays: Option<Vec<String>>,
) -> anyhow::Result<Endpoint> {
    listen_at(machines, identity, relays, None).await
}

async fn listen_at(
    machines: &Arc<Machines>,
    identity: &super::identity::IdentityKey,
    relays: Option<Vec<String>>,
    bind_addr: Option<SocketAddr>,
) -> anyhow::Result<Endpoint> {
    let mode = match relays.as_deref() {
        None => RelayMode::Default,
        Some([]) => RelayMode::Disabled,
        Some(urls) => RelayMode::custom(
            urls.iter()
                .map(|url| url.parse::<iroh::RelayUrl>())
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    machines.configure_relays(matches!(&mode, RelayMode::Custom(_)));
    let mut builder = if bind_addr.is_some() {
        Endpoint::builder(presets::Minimal)
    } else {
        Endpoint::builder(presets::N0)
    }
    .secret_key(SecretKey::from_bytes(&identity.seed))
    .relay_mode(mode)
    .alpns(vec![ALPN.to_vec()]);
    if let Some(addr) = bind_addr {
        builder = builder.bind_addr(addr)?;
    }
    let endpoint = builder.bind().await?;

    let endpoint_loop = endpoint.clone();
    let machines_loop = machines.clone();
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    tokio::spawn(async move {
        while let Some(incoming) = endpoint_loop.accept().await {
            if !machines_loop.is_enabled() {
                incoming.refuse();
                continue;
            }
            let Ok(permit) = handshakes.clone().try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let machines = machines_loop.clone();
            tokio::spawn(async move {
                let connection = match incoming.accept() {
                    Ok(connecting) => {
                        match tokio::time::timeout(link::HANDSHAKE_DEADLINE, connecting).await {
                            Ok(Ok(connection)) => connection,
                            _ => return,
                        }
                    }
                    Err(_) => return,
                };
                let (send, receive) =
                    match tokio::time::timeout(link::HANDSHAKE_DEADLINE, connection.accept_bi())
                        .await
                    {
                        Ok(Ok(streams)) => streams,
                        Ok(Err(_)) => return,
                        Err(_) => return,
                    };
                let carrier = Arc::new(IrohCarrier {
                    send: Mutex::new(send),
                    receive: Mutex::new(receive),
                    held: Mutex::new(Vec::new()),
                    info: connection_info(&connection),
                    _connection: connection.clone(),
                });
                let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
                let server_machines = machines.clone();
                let server_task = tokio::spawn(async move {
                    server_machines
                        .serve_carrier_with_ready(carrier, link::FixedKeys::default(), ready_tx)
                        .await
                });
                let _ = ready_rx.await;
                drop(permit);
                let _ = server_task.await;
                connection.close(iroh::endpoint::VarInt::from_u32(100), b"link closed");
            });
        }
    });
    Ok(endpoint)
}

/// Dial an Iroh home using the same Noise link protocol as WebSocket machine links.
pub async fn dial(
    endpoint: &Endpoint,
    home: [u8; 32],
    identity: &super::identity::IdentityKey,
    secret: Option<[u8; 32]>,
) -> Result<super::link::DialedWorkerLink, LinkError> {
    let home_id = iroh::EndpointId::from_bytes(&home).map_err(|_| LinkError::Refused)?;
    dial_to_addr(
        endpoint,
        iroh::EndpointAddr::new(home_id),
        home,
        identity,
        secret,
    )
    .await
}

/// Dial a known endpoint address and complete the standard machine Noise handshake.
pub async fn dial_to_addr(
    endpoint: &Endpoint,
    address: iroh::EndpointAddr,
    home: [u8; 32],
    identity: &super::identity::IdentityKey,
    secret: Option<[u8; 32]>,
) -> Result<super::link::DialedWorkerLink, LinkError> {
    let connection = endpoint
        .connect(address, ALPN)
        .await
        .map_err(|_| LinkError::Closed)?;
    let (send, receive) = connection.open_bi().await.map_err(|_| LinkError::Closed)?;
    let carrier: Arc<dyn Carrier> = Arc::new(IrohCarrier {
        send: Mutex::new(send),
        receive: Mutex::new(receive),
        held: Mutex::new(Vec::new()),
        info: connection_info(&connection),
        _connection: connection,
    });
    link::connect_worker_side(
        carrier,
        link::DialOptions {
            home_public_key: home,
            identity,
            secret,
            fixed: link::FixedKeys::default(),
        },
    )
    .await
}

/// Create a worker endpoint using the relay policy carried by a join token and dial its home.
/// The caller keeps the returned endpoint alive for the lifetime of the link.
pub async fn dial_with_relays(
    home: [u8; 32],
    identity: &super::identity::IdentityKey,
    secret: Option<[u8; 32]>,
    relays: Option<Vec<String>>,
) -> anyhow::Result<(Endpoint, super::link::DialedWorkerLink)> {
    let mode = match relays.as_deref() {
        None => RelayMode::Default,
        Some([]) => RelayMode::Disabled,
        Some(urls) => RelayMode::custom(
            urls.iter()
                .map(|url| url.parse::<iroh::RelayUrl>())
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(SecretKey::from_bytes(&identity.seed))
        .relay_mode(mode)
        .bind()
        .await?;
    let link = dial(&endpoint, home, identity, secret).await?;
    Ok((endpoint, link))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::EnvironmentDriver;
    use base64::Engine as _;
    use iroh::{EndpointAddr, TransportAddr};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    #[tokio::test]
    async fn local_iroh_link_uses_noise_auth_and_serves_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = oc_storage::Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let machines = Machines::new(db, dir.path());
        machines.set_enabled(true);
        machines.add("alpha").unwrap();
        let invite = machines.invite("alpha", vec![], false).unwrap();
        let join = super::super::join::decode(&invite.join).unwrap();
        let home_identity = machines.home_identity().unwrap();
        let worker_identity = super::super::identity::IdentityKey::generate();

        let home_endpoint = listen_at(
            &machines,
            &home_identity,
            Some(Vec::new()),
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)),
        )
        .await
        .unwrap();
        assert_eq!(home_endpoint.id().as_bytes(), &home_identity.public_key);
        let worker_endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&worker_identity.seed))
            .relay_mode(RelayMode::Disabled)
            .bind_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .unwrap()
            .bind()
            .await
            .unwrap();
        let direct = home_endpoint
            .bound_sockets()
            .into_iter()
            .next()
            .expect("home endpoint has a bound socket");
        let address = EndpointAddr::from_parts(home_endpoint.id(), [TransportAddr::Ip(direct)]);

        let mut worker = dial_to_addr(
            &worker_endpoint,
            address,
            home_identity.public_key,
            &worker_identity,
            Some(join.secret),
        )
        .await
        .expect("worker completes the machine Noise handshake");
        worker
            .send
            .send(super::super::wire::FromWorker::Hello {
                protocol: super::super::wire::PROTOCOL,
                instance: "iroh-worker".into(),
                os: "linux".into(),
                arch: "x64".into(),
                home: "/home/alpha".into(),
                version: Some("0.2.0".into()),
                processes: vec![],
                links: vec![],
            })
            .unwrap();

        let worker_send = worker.send.clone();
        tokio::spawn(async move {
            while let Some(message) = worker.messages.recv().await {
                if let super::super::wire::ToWorker::Fs(call) = message {
                    let _ = worker_send.send(super::super::wire::FromWorker::Fs {
                        req: call.req,
                        ok: true,
                        result: Some(serde_json::json!({
                            "info": { "type": "file", "size": 4, "mtimeMs": 1.0 },
                            "bytes": base64::engine::general_purpose::STANDARD.encode(b"iroh")
                        })),
                        error: None,
                    });
                }
            }
        });

        let machine = machines.get("alpha").unwrap();
        let mut observed = None;
        for _ in 0..50 {
            observed = machine.describe();
            if observed.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let info = observed.expect("Iroh connection metadata is recorded");
        assert_eq!(info.kind, ConnectionKind::Iroh);
        assert!(matches!(
            info.path,
            Some(ConnectionPath::Direct | ConnectionPath::Relayed)
        ));
        assert_eq!(info.path, Some(ConnectionPath::Direct));
        let (_, contents) = machine.read("/etc/issue", None).await.unwrap();
        assert_eq!(contents, b"iroh");

        worker_endpoint.close().await;
        home_endpoint.close().await;
    }
}

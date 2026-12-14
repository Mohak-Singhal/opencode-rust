//! Authenticated Noise XX handshake link (`packages/core/src/machine/link.ts`).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use super::frames::{
    Carrier, ConnectionInfo, LinkError, REKEY_INTERVAL, RekeyCipherHalf, RekeyTransport,
    read_frame, write_frame,
};
use super::identity::{self, IdentityKey, KEY_BYTES, SIGNATURE_BYTES};
use super::machines::is_valid_machine_name;
use super::noise::{Handshake, KeyPair};
use super::outbox;
use super::wire::{FromWorker, Hello, PROTOCOL, ToWorker};

const PROLOGUE: &[u8] = b"opencode-link-v1";
const HOME_PREFIX: &[u8] = b"opencode-link-v1/home:";
const MACHINE_PREFIX: &[u8] = b"opencode-link-v1/machine:";
const TAG_BYTES: usize = 16;
const NO_SECRET: [u8; KEY_BYTES] = [0u8; KEY_BYTES];

const FIRST_LEN: usize = KEY_BYTES;
const SECOND_LEN: usize =
    KEY_BYTES + KEY_BYTES + TAG_BYTES + (KEY_BYTES + SIGNATURE_BYTES) + TAG_BYTES;
const THIRD_LEN: usize =
    KEY_BYTES + TAG_BYTES + (KEY_BYTES + SIGNATURE_BYTES + 1 + KEY_BYTES) + TAG_BYTES;
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Default)]
pub struct FixedKeys {
    pub static_kp: Option<KeyPair>,
    pub ephemeral_kp: Option<KeyPair>,
    pub rekey_interval: Option<u64>,
}

pub struct DialOptions<'a> {
    pub home_public_key: [u8; KEY_BYTES],
    pub identity: &'a IdentityKey,
    pub secret: Option<[u8; KEY_BYTES]>,
    pub fixed: FixedKeys,
}

pub struct AcceptedHandshake {
    pub machine: String,
    pub peer_key: [u8; KEY_BYTES],
    pub send: RekeyCipherHalf,
    pub receive: RekeyCipherHalf,
}

pub struct DialedHandshake {
    pub machine: String,
    pub send: RekeyCipherHalf,
    pub receive: RekeyCipherHalf,
}

pub struct ServedConnection {
    pub machine: String,
    pub peer_key: [u8; KEY_BYTES],
    pub hello: Hello,
    pub send: outbox::OutboundSender,
    pub messages: mpsc::UnboundedReceiver<FromWorker>,
    pub carrier: Arc<dyn Carrier>,
}

pub struct DialedWorkerLink {
    pub machine: String,
    pub send: mpsc::UnboundedSender<FromWorker>,
    pub messages: outbox::OutboundReceiver,
}

#[derive(Debug, Clone)]
pub struct PeerAuth {
    pub key: [u8; KEY_BYTES],
    pub has_secret: bool,
    pub secret: [u8; KEY_BYTES],
}

pub fn to_welcome_name(machine: &str) -> String {
    if is_valid_machine_name(machine) {
        return machine.to_string();
    }
    let slug: String = machine
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let candidate = if slug.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
        slug
    } else {
        format!("w-{slug}")
    };
    let clipped: String = candidate.chars().take(63).collect();
    if is_valid_machine_name(&clipped) {
        clipped
    } else {
        "workspace".to_string()
    }
}

fn concat_slices(parts: &[&[u8]]) -> Vec<u8> {
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(total);
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

async fn receive_exact_len(carrier: &dyn Carrier, expected: usize) -> Result<Vec<u8>, LinkError> {
    let msg = carrier.receive().await?;
    if msg.len() == expected {
        Ok(msg)
    } else {
        Err(LinkError::Refused)
    }
}

pub async fn accept_handshake<F, Fut>(
    carrier: &dyn Carrier,
    home_identity: &IdentityKey,
    authenticate: F,
    fixed: FixedKeys,
) -> Result<AcceptedHandshake, LinkError>
where
    F: FnOnce(PeerAuth) -> Fut,
    Fut: std::future::Future<Output = Result<String, LinkError>>,
{
    let fut = async {
        let local = fixed.static_kp.unwrap_or_else(KeyPair::generate);
        let mut noise = Handshake::new(false, PROLOGUE, local, fixed.ephemeral_kp);

        let m1 = receive_exact_len(carrier, FIRST_LEN).await?;
        noise.read(&m1)?;
        let h1 = noise.hash().ok_or(LinkError::Refused)?;

        let sig_input = concat_slices(&[HOME_PREFIX, &local.public_key, &h1]);
        let sig = home_identity.sign(&sig_input);
        let payload2 = concat_slices(&[&home_identity.public_key, &sig]);
        let m2 = noise.write(&payload2)?;
        carrier.send(m2).await?;

        let h2 = noise.hash().ok_or(LinkError::Refused)?;
        let m3 = receive_exact_len(carrier, THIRD_LEN).await?;
        let payload3 = noise.read(&m3)?;
        if payload3.len() != KEY_BYTES + SIGNATURE_BYTES + 1 + KEY_BYTES {
            return Err(LinkError::Refused);
        }
        let mut peer_key = [0u8; KEY_BYTES];
        peer_key.copy_from_slice(&payload3[..KEY_BYTES]);
        let peer_sig = &payload3[KEY_BYTES..KEY_BYTES + SIGNATURE_BYTES];
        let remote_static = noise.remote_static().ok_or(LinkError::Refused)?;
        let expected_signed = concat_slices(&[MACHINE_PREFIX, &remote_static, &h2]);
        if !identity::verify(&peer_key, &expected_signed, peer_sig) {
            return Err(LinkError::Refused);
        }

        let flag = payload3[KEY_BYTES + SIGNATURE_BYTES];
        let secret_slice = &payload3[KEY_BYTES + SIGNATURE_BYTES + 1..];
        if flag > 1 || (flag == 0 && secret_slice != NO_SECRET) {
            return Err(LinkError::Refused);
        }
        let mut secret = [0u8; KEY_BYTES];
        secret.copy_from_slice(secret_slice);

        let machine = authenticate(PeerAuth {
            key: peer_key,
            has_secret: flag == 1,
            secret,
        })
        .await?;

        let mut ciphers = RekeyTransport::new(
            noise.split()?,
            fixed.rekey_interval.unwrap_or(REKEY_INTERVAL),
        );
        let welcome = to_welcome_name(&machine);
        let encrypted_welcome = ciphers.send.encrypt(welcome.as_bytes())?;
        carrier.send(encrypted_welcome).await?;

        Ok(AcceptedHandshake {
            machine,
            peer_key,
            send: ciphers.send,
            receive: ciphers.receive,
        })
    };

    match tokio::time::timeout(HANDSHAKE_DEADLINE, fut).await {
        Ok(res) => res,
        Err(_) => Err(LinkError::Refused),
    }
}

pub async fn dial_handshake(
    carrier: &dyn Carrier,
    options: DialOptions<'_>,
) -> Result<DialedHandshake, LinkError> {
    let secret = options.secret.unwrap_or(NO_SECRET);
    let local = options.fixed.static_kp.unwrap_or_else(KeyPair::generate);
    let mut noise = Handshake::new(true, PROLOGUE, local, options.fixed.ephemeral_kp);

    let m1 = noise.write(&[])?;
    carrier.send(m1).await?;

    let h1 = noise.hash().ok_or(LinkError::Refused)?;
    let m2 = receive_exact_len(carrier, SECOND_LEN).await?;
    let payload2 = noise.read(&m2)?;
    if payload2.len() != KEY_BYTES + SIGNATURE_BYTES {
        return Err(LinkError::Refused);
    }
    let home_sig = &payload2[KEY_BYTES..];
    let remote_static = noise.remote_static().ok_or(LinkError::Refused)?;
    let expected_signed = concat_slices(&[HOME_PREFIX, &remote_static, &h1]);
    if payload2[..KEY_BYTES] != options.home_public_key
        || !identity::verify(&options.home_public_key, &expected_signed, home_sig)
    {
        return Err(LinkError::Refused);
    }

    let h2 = noise.hash().ok_or(LinkError::Refused)?;
    let peer_signed = concat_slices(&[MACHINE_PREFIX, &local.public_key, &h2]);
    let peer_sig = options.identity.sign(&peer_signed);
    let flag = [if options.secret.is_some() { 1u8 } else { 0u8 }];
    let payload3 = concat_slices(&[&options.identity.public_key, &peer_sig, &flag, &secret]);
    let m3 = noise.write(&payload3)?;
    carrier.send(m3).await?;

    let mut ciphers = RekeyTransport::new(
        noise.split()?,
        options.fixed.rekey_interval.unwrap_or(REKEY_INTERVAL),
    );
    let welcome_ct = carrier.receive().await?;
    let welcome_bytes = ciphers.receive.decrypt(&welcome_ct)?;
    let welcome = std::str::from_utf8(&welcome_bytes)
        .map_err(|_| LinkError::Refused)?
        .to_string();
    if !is_valid_machine_name(&welcome) {
        return Err(LinkError::Refused);
    }
    Ok(DialedHandshake {
        machine: welcome,
        send: ciphers.send,
        receive: ciphers.receive,
    })
}

pub fn decode_hello(bytes: &[u8]) -> Result<Hello, LinkError> {
    let raw = std::str::from_utf8(bytes).map_err(|_| LinkError::Refused)?;
    let val: serde_json::Value = serde_json::from_str(raw).map_err(|_| LinkError::Refused)?;
    if val.get("type").and_then(|v| v.as_str()) != Some("hello") {
        return Err(LinkError::Refused);
    }
    if val.get("protocol").and_then(|v| v.as_u64()) != Some(PROTOCOL as u64) {
        return Err(LinkError::Refused);
    }
    serde_json::from_value::<Hello>(val).map_err(|_| LinkError::Refused)
}

pub async fn serve_with<F, Fut>(
    carrier: Arc<dyn Carrier>,
    home_identity: &IdentityKey,
    authenticate: F,
    fixed: FixedKeys,
) -> Result<ServedConnection, LinkError>
where
    F: FnOnce(PeerAuth) -> Fut,
    Fut: std::future::Future<Output = Result<String, LinkError>>,
{
    let (machine, peer_key, mut send_half, mut recv_half, hello) =
        match tokio::time::timeout(HANDSHAKE_DEADLINE, async {
            let accepted =
                accept_handshake(carrier.as_ref(), home_identity, authenticate, fixed).await?;
            let peer_key = accepted.peer_key;
            let mut receive = accepted.receive;
            let hello_bytes = read_frame(carrier.as_ref(), &mut receive).await?;
            let hello = decode_hello(&hello_bytes)?;
            Ok::<_, LinkError>((accepted.machine, peer_key, accepted.send, receive, hello))
        })
        .await
        {
            Ok(Ok(tuple)) => tuple,
            Ok(Err(_)) | Err(_) => return Err(LinkError::Refused),
        };

    let (to_tx, mut to_rx) = outbox::channel();
    let (from_tx, from_rx) = mpsc::unbounded_channel::<FromWorker>();

    let writer_carrier = carrier.clone();
    tokio::spawn(async move {
        while let Some(msg) = to_rx.recv().await {
            let Ok(json) = serde_json::to_vec(&msg) else {
                break;
            };
            if write_frame(writer_carrier.as_ref(), &mut send_half, &json)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let reader_carrier = carrier.clone();
    tokio::spawn(async move {
        while let Ok(bytes) = read_frame(reader_carrier.as_ref(), &mut recv_half).await {
            let Ok(raw) = std::str::from_utf8(&bytes) else {
                break;
            };
            let Ok(msg) = serde_json::from_str::<FromWorker>(raw) else {
                break;
            };
            // A second hello is invalid.
            if matches!(msg, FromWorker::Hello { .. }) {
                break;
            }
            if from_tx.send(msg).is_err() {
                break;
            }
        }
    });

    Ok(ServedConnection {
        machine,
        peer_key,
        hello,
        send: to_tx,
        messages: from_rx,
        carrier,
    })
}

pub async fn connect_worker_side(
    carrier: Arc<dyn Carrier>,
    options: DialOptions<'_>,
) -> Result<DialedWorkerLink, LinkError> {
    let dialed = dial_handshake(carrier.as_ref(), options).await?;
    let mut send_half = dialed.send;
    let mut recv_half = dialed.receive;

    let (from_tx, mut from_rx) = mpsc::unbounded_channel::<FromWorker>();
    let (to_tx, to_rx) = outbox::channel();

    let writer_carrier = carrier.clone();
    tokio::spawn(async move {
        while let Some(msg) = from_rx.recv().await {
            let Ok(json) = serde_json::to_vec(&msg) else {
                break;
            };
            if write_frame(writer_carrier.as_ref(), &mut send_half, &json)
                .await
                .is_err()
            {
                break;
            }
        }
    });

    let reader_carrier = carrier;
    tokio::spawn(async move {
        while let Ok(bytes) = read_frame(reader_carrier.as_ref(), &mut recv_half).await {
            let Ok(raw) = std::str::from_utf8(&bytes) else {
                break;
            };
            let Ok(msg) = serde_json::from_str::<ToWorker>(raw) else {
                break;
            };
            if to_tx.send(msg).is_err() {
                break;
            }
        }
    });

    Ok(DialedWorkerLink {
        machine: dialed.machine,
        send: from_tx,
        messages: to_rx,
    })
}

pub async fn serve_direct(
    carrier: Arc<dyn Carrier>,
    home_identity: &IdentityKey,
    machine_id: String,
    peer_key: [u8; KEY_BYTES],
    fixed: FixedKeys,
) -> Result<ServedConnection, LinkError> {
    serve_with(
        carrier,
        home_identity,
        move |peer| async move {
            if !peer.has_secret && peer.key == peer_key {
                Ok(machine_id)
            } else {
                Err(LinkError::Refused)
            }
        },
        fixed,
    )
    .await
}

pub fn describe_carrier(carrier: &dyn Carrier) -> Option<ConnectionInfo> {
    carrier.describe()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DuplexCarrier {
        tx: mpsc::UnboundedSender<Vec<u8>>,
        rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    }

    impl DuplexCarrier {
        fn pair() -> (Arc<Self>, Arc<Self>) {
            let (a_tx, b_rx) = mpsc::unbounded_channel();
            let (b_tx, a_rx) = mpsc::unbounded_channel();
            (
                Arc::new(Self {
                    tx: a_tx,
                    rx: tokio::sync::Mutex::new(a_rx),
                }),
                Arc::new(Self {
                    tx: b_tx,
                    rx: tokio::sync::Mutex::new(b_rx),
                }),
            )
        }
    }

    #[async_trait::async_trait]
    impl Carrier for DuplexCarrier {
        async fn send(&self, message: Vec<u8>) -> Result<(), LinkError> {
            self.tx.send(message).map_err(|_| LinkError::Closed)
        }

        async fn receive(&self) -> Result<Vec<u8>, LinkError> {
            self.rx.lock().await.recv().await.ok_or(LinkError::Closed)
        }
    }

    #[tokio::test]
    async fn link_serve_and_dial_roundtrip_and_refusals() {
        let home = IdentityKey::generate();
        let worker = IdentityKey::generate();
        let secret = [0x42u8; 32];

        let (c_home, c_worker) = DuplexCarrier::pair();
        let home_pub = home.public_key;

        let accept_task = tokio::spawn(async move {
            serve_with(
                c_home,
                &home,
                move |peer| async move {
                    assert!(peer.has_secret);
                    assert_eq!(peer.secret, secret);
                    assert_eq!(peer.key, worker.public_key);
                    Ok("box-1".to_string())
                },
                FixedKeys::default(),
            )
            .await
        });

        let mut dialed = connect_worker_side(
            c_worker,
            DialOptions {
                home_public_key: home_pub,
                identity: &worker,
                secret: Some(secret),
                fixed: FixedKeys::default(),
            },
        )
        .await
        .expect("dial succeeds");
        assert_eq!(dialed.machine, "box-1");

        dialed
            .send
            .send(FromWorker::Hello {
                protocol: PROTOCOL,
                instance: "inst-1".into(),
                os: "linux".into(),
                arch: "x64".into(),
                home: "/root".into(),
                version: Some("0.2.0".into()),
                processes: vec![],
                links: vec![],
            })
            .unwrap();

        let served = accept_task.await.unwrap().expect("serve succeeds");
        assert_eq!(served.machine, "box-1");
        assert_eq!(served.hello.home, "/root");

        // Send a command home -> worker
        served
            .send
            .send(ToWorker::Release { id: "p1".into() })
            .unwrap();
        let recv_msg = dialed.messages.recv().await.unwrap();
        assert_eq!(recv_msg, ToWorker::Release { id: "p1".into() });
    }
}

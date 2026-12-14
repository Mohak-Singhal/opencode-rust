//! The public TLS listener: SNI routing and connection handling.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use super::{Inner, ToBridge, ToPublic, bridge};

/// The SNI in a TLS ClientHello record, or `None` if there is none (or more bytes are needed).
pub fn client_hello_sni(data: &[u8]) -> Option<String> {
    if data.len() < 5 || data[0] != 22 {
        return None;
    }
    let record_len = u16::from_be_bytes([data[3], data[4]]) as usize;
    let record = data.get(5..5 + record_len)?;
    if record.first() != Some(&1) {
        return None;
    }
    let mut i = 4 + 2 + 32;
    let session = *record.get(i)? as usize;
    i += 1 + session;
    let suites = u16::from_be_bytes([*record.get(i)?, *record.get(i + 1)?]) as usize;
    i += 2 + suites;
    let compression = *record.get(i)? as usize;
    i += 1 + compression;
    let ext_len = u16::from_be_bytes([*record.get(i)?, *record.get(i + 1)?]) as usize;
    i += 2;
    let end = i + ext_len;
    while i + 4 <= end {
        let kind = u16::from_be_bytes([record[i], record[i + 1]]);
        let len = u16::from_be_bytes([record[i + 2], record[i + 3]]) as usize;
        let body = record.get(i + 4..i + 4 + len)?;
        if kind == 0 && body.len() >= 5 {
            let name_len = u16::from_be_bytes([body[3], body[4]]) as usize;
            return Some(String::from_utf8_lossy(body.get(5..5 + name_len)?).into_owned());
        }
        i += 4 + len;
    }
    None
}

pub(super) async fn public_connection(
    inner: Arc<Inner>,
    mut socket: tokio::net::TcpStream,
    peer: SocketAddr,
) {
    let mut first = Vec::new();
    let sni = loop {
        let mut chunk = [0u8; 4096];
        let n = match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        first.extend_from_slice(&chunk[..n]);
        if first.len() >= 5 {
            let need = 5 + u16::from_be_bytes([first[3], first[4]]) as usize;
            if first.len() >= need {
                break client_hello_sni(&first);
            }
        }
        if first.len() > 64 * 1024 {
            return;
        }
    };
    let Some(sni) = sni else { return };
    let bridge = {
        let bridges = inner.bridges.lock();
        bridges
            .iter()
            .rev()
            .find(|b| {
                let sni = sni.to_lowercase();
                sni == b.hostname || sni.ends_with(&format!(".{}", b.hostname))
            })
            .cloned()
    };
    let Some(bridge) = bridge else {
        inner.record(json!({"public": "no bridge", "sni": sni}));
        return;
    };
    let conn = inner.next_conn.fetch_add(1, Ordering::SeqCst);
    let (tx, mut rx) = mpsc::unbounded_channel::<ToPublic>();
    bridge.conns.lock().insert(conn, tx);
    let open =
        json!({"type": "open", "conn": conn, "peer": peer.to_string(), "sni": sni, "alpn": ""});
    let _ = bridge.tx.send(ToBridge::Text(open.to_string()));
    let mut frame = conn.to_be_bytes().to_vec();
    frame.extend_from_slice(&first);
    let _ = bridge.tx.send(ToBridge::Binary(frame));
    let (mut read, mut write) = socket.into_split();
    let to_bridge = bridge.tx.clone();
    let reader = tokio::spawn(async move {
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            match read.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut frame = conn.to_be_bytes().to_vec();
                    frame.extend_from_slice(&buffer[..n]);
                    if to_bridge.send(ToBridge::Binary(frame)).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = to_bridge.send(ToBridge::Text(
            json!({"type": "end", "conn": conn}).to_string(),
        ));
    });
    while let Some(message) = rx.recv().await {
        match message {
            ToPublic::Data(bytes) => {
                if write.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            ToPublic::End => {
                let _ = write.shutdown().await;
            }
            ToPublic::Reset => {
                reader.abort();
                return;
            }
        }
    }
    let _ = reader.await;
}

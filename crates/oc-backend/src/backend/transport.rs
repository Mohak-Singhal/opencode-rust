//! Browser and machine-link transport adapters.

use std::sync::Arc;

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};

pub(super) struct BrowserTunnelSessionImpl {
    pub(super) browsers: Arc<oc_core::browser::Browsers>,
    pub(super) binding: oc_core::browser::gateway::Binding,
}

pub(super) struct MachineLinkSessionImpl {
    pub(super) machines: Arc<oc_core::machine::Machines>,
}

#[async_trait]
impl oc_server::MachineLinkSession for MachineLinkSessionImpl {
    async fn run(&self, socket: axum::extract::ws::WebSocket) {
        use axum::extract::ws::Message;
        use oc_core::machine::frames::{
            ConnectionInfo, ConnectionKind, ConnectionPath, MAX_ENCRYPTED_FRAME,
        };
        use oc_core::machine::link::FixedKeys;
        use oc_core::machine::worker_client::ChannelCarrier;

        let (mut sink, mut stream) = socket.split();
        let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

        let carrier = ChannelCarrier::new(
            out_tx,
            in_rx,
            Some(ConnectionInfo {
                kind: ConnectionKind::Websocket,
                path: Some(ConnectionPath::Direct),
                rtt: None,
            }),
        );

        let writer = tokio::spawn(async move {
            while let Some(bytes) = out_rx.recv().await {
                if sink.send(Message::Binary(bytes.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let reader = tokio::spawn(async move {
            while let Some(Ok(msg)) = stream.next().await {
                match msg {
                    Message::Binary(bytes) => {
                        if bytes.len() > MAX_ENCRYPTED_FRAME || in_tx.send(bytes.to_vec()).is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => {}
                    Message::Text(_) => break,
                }
            }
        });

        let _ = self
            .machines
            .serve_carrier(carrier, FixedKeys::default())
            .await;

        writer.abort();
        reader.abort();
    }
}

#[async_trait]
impl oc_server::BrowserTunnelSession for BrowserTunnelSessionImpl {
    async fn run(&self, socket: axum::extract::ws::WebSocket) {
        let (sink, stream) = socket.split();
        let adapter = AxumBrowserSocket { sink, stream };
        let _ = self
            .browsers
            .serve_tunnel(self.binding.clone(), Box::new(adapter))
            .await;
    }
}

struct AxumBrowserSocket {
    sink: futures::stream::SplitSink<axum::extract::ws::WebSocket, axum::extract::ws::Message>,
    stream: futures::stream::SplitStream<axum::extract::ws::WebSocket>,
}

#[async_trait]
impl oc_core::browser::stream_mux::BinarySocket for AxumBrowserSocket {
    async fn recv(&mut self) -> Option<Result<Vec<u8>, String>> {
        use axum::extract::ws::Message;
        loop {
            match self.stream.next().await? {
                Ok(Message::Binary(bytes)) => return Some(Ok(bytes.to_vec())),
                Ok(Message::Close(_)) => return None,
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Ok(Message::Text(_)) => return Some(Err("text frames are not supported".into())),
                Err(error) => return Some(Err(error.to_string())),
            }
        }
    }

    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
        self.sink
            .send(axum::extract::ws::Message::Binary(frame.into()))
            .await
            .map_err(|error| error.to_string())
    }

    async fn close(&mut self, code: u16, reason: &str) {
        let frame = axum::extract::ws::CloseFrame {
            code,
            reason: reason.to_string().into(),
        };
        let _ = self
            .sink
            .send(axum::extract::ws::Message::Close(Some(frame)))
            .await;
    }
}

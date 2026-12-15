use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

struct TestSocket {
    incoming: mpsc::Receiver<Vec<u8>>,
    outgoing: mpsc::Sender<Vec<u8>>,
}

#[async_trait]
impl BinarySocket for TestSocket {
    async fn recv(&mut self) -> Option<Result<Vec<u8>, String>> {
        self.incoming.recv().await.map(Ok)
    }
    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
        self.outgoing
            .send(frame)
            .await
            .map_err(|_| "test receiver closed".into())
    }
    async fn close(&mut self, _code: u16, _reason: &str) {}
}

async fn recv_frame(rx: &mut mpsc::Receiver<Vec<u8>>) -> Frame {
    let bytes = tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("mux response timed out")
        .expect("mux closed");
    stream_wire::decode(&bytes).unwrap()
}

#[tokio::test]
async fn websocket_frames_open_tcp_and_relay_data_with_flow_control() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut data = [0; 4096];
        loop {
            let n = socket.read(&mut data).await.unwrap();
            if n == 0 {
                break;
            }
            socket.write_all(&data[..n]).await.unwrap();
        }
        socket.shutdown().await.unwrap();
    });

    let (to_mux, incoming) = mpsc::channel(16);
    let (outgoing, mut from_mux) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(serve(
        Box::new(TestSocket { incoming, outgoing }),
        Arc::new(Mutex::new(Policy::new(false, []))),
        cancel.clone(),
    ));

    to_mux
        .send(
            stream_wire::encode(&Frame::Open {
                stream_id: 3,
                host: "localhost".into(),
                port,
                initial_window: 4096,
            })
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        recv_frame(&mut from_mux).await,
        Frame::Opened {
            stream_id: 3,
            initial_window: WINDOW
        }
    );

    to_mux
        .send(
            stream_wire::encode(&Frame::Data {
                stream_id: 3,
                data: b"hello".to_vec(),
            })
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        recv_frame(&mut from_mux).await,
        Frame::Data {
            stream_id: 3,
            data: b"hello".to_vec()
        }
    );

    to_mux
        .send(stream_wire::encode(&Frame::Fin { stream_id: 3 }).unwrap())
        .await
        .unwrap();
    assert_eq!(recv_frame(&mut from_mux).await, Frame::Fin { stream_id: 3 });
    cancel.cancel();
    assert_eq!(task.await.unwrap().code, 4001);
}

#[tokio::test]
async fn metadata_targets_are_rejected_before_connecting() {
    let (to_mux, incoming) = mpsc::channel(4);
    let (outgoing, mut from_mux) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(serve(
        Box::new(TestSocket { incoming, outgoing }),
        Arc::new(Mutex::new(Policy::new(true, []))),
        cancel.clone(),
    ));
    to_mux
        .send(
            stream_wire::encode(&Frame::Open {
                stream_id: 8,
                host: "metadata.google.internal".into(),
                port: 80,
                initial_window: 4096,
            })
            .unwrap(),
        )
        .await
        .unwrap();
    let response = recv_frame(&mut from_mux).await;
    assert!(matches!(
        response,
        Frame::Reset {
            stream_id: 8,
            code: ResetCode::PolicyDenied,
            ..
        }
    ));
    cancel.cancel();
    task.await.unwrap();
}

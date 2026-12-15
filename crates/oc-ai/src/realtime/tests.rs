use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A one-shot HTTP server that answers each request with `reply`, recording the request line and body.
async fn stub(
    path: &str,
    reply: String,
    status: &str,
) -> (String, tokio::task::JoinHandle<(String, String)>) {
    let (path, status) = (path.to_string(), status.to_string());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let mut read = 0;
        // Read until the body announced by Content-Length has arrived.
        loop {
            let n = stream.read(&mut buf[read..]).await.unwrap();
            if n == 0 {
                break;
            }
            read += n;
            let text = String::from_utf8_lossy(&buf[..read]).to_string();
            let headers_end = text.find("\r\n\r\n");
            let Some(headers_end) = headers_end else {
                continue;
            };
            let length = text[..headers_end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    (name.eq_ignore_ascii_case("content-length"))
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if read >= headers_end + 4 + length {
                break;
            }
        }
        let request = String::from_utf8_lossy(&buf[..read]).to_string();
        let head = request.split("\r\n\r\n").next().unwrap().to_string();
        let body = request
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.flush().await;
        assert!(head.starts_with("POST "), "{head}");
        assert!(head.contains(&path), "{head} did not request {path}");
        (head, body)
    });
    (format!("http://{addr}"), handle)
}

fn engine(id: &str) -> Engine {
    *ENGINES.iter().find(|engine| engine.id == id).unwrap()
}

#[test]
fn only_the_transports_an_engine_speaks_are_accepted() {
    assert!(
        unsupported_transport(
            engine("openai-live"),
            "gpt-live-1.1",
            TransportType::Websocket
        )
        .is_some()
    );
    assert!(
        unsupported_transport(engine("openai-live"), "gpt-live-1.1", TransportType::Webrtc)
            .is_none()
    );
    assert!(
        unsupported_transport(
            engine("gemini-live"),
            "gemini-4-live",
            TransportType::Webrtc
        )
        .is_some()
    );
    assert_eq!(
        unsupported_transport(
            engine("xai-realtime"),
            "grok-voice-3.0",
            TransportType::Webrtc
        )
        .unwrap(),
        "grok-voice-3.0 only supports websocket transport"
    );
}

#[tokio::test]
async fn gpt_live_returns_the_answer_to_the_callers_offer() {
    let (base, server) = stub(
        "/live/sessions",
        json!({ "transport": { "sdp": "v=0 answer" } }).to_string(),
        "200 OK",
    )
    .await;
    let http = reqwest::Client::new();
    let transport = connect(
        &http,
        &ConnectInput {
            engine: engine("openai-live"),
            model: "gpt-realtime".into(),
            api_key: "sk-test".into(),
            base_url: Some(base),
            headers: None,
            session: Some(serde_json::Map::from_iter([(
                "instructions".into(),
                json!("be brief"),
            )])),
            transport: TransportInput::Webrtc {
                sdp: "v=0 offer".into(),
                dcid: None,
            },
        },
    )
    .await
    .unwrap();
    assert_eq!(
        transport,
        Transport::Webrtc {
            sdp: "v=0 answer".into()
        }
    );
    let (head, body) = server.await.unwrap();
    assert!(head.contains("authorization: Bearer sk-test"), "{head}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["session"]["model"], "gpt-realtime");
    assert_eq!(body["session"]["instructions"], "be brief");
    assert_eq!(body["transport"]["sdp"], "v=0 offer");
}

#[tokio::test]
async fn a_websocket_secret_becomes_the_dial_url() {
    let (base, server) = stub(
        "/realtime/client_secrets",
        json!({ "value": "ek_123", "expires_at": 1_800_000_000 }).to_string(),
        "200 OK",
    )
    .await;
    let http = reqwest::Client::new();
    // xAI's base URL is fixed, so this drives the shared secret call through GPT-Live's host instead.
    let transport = client_secret(
        &http,
        "xai-realtime",
        &base,
        "grok voice/1",
        "k-test",
        &json!({ "expires_after": { "seconds": 60 } }),
    )
    .await
    .unwrap();
    let Transport::Websocket {
        url,
        token,
        expires_at,
    } = transport
    else {
        panic!("a client secret is a WebSocket");
    };
    assert_eq!(token, "ek_123");
    assert_eq!(expires_at, 1_800_000_000.0);
    assert!(
        url.starts_with("ws://"),
        "{url} must follow the host's scheme"
    );
    assert!(url.ends_with("/realtime?model=grok%20voice%2F1"), "{url}");
    let (_head, body) = server.await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["expires_after"]["seconds"],
        60
    );
}

#[test]
fn google_wants_the_setup_now_with_a_whole_number_of_seconds() {
    assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso8601(1_800_000_000_123), "2027-01-15T08:00:00.123Z");
    assert_eq!(urlencode("gemini-live-2.5"), "gemini-live-2.5");
    assert_eq!(urlencode("a b/c"), "a%20b%2Fc");
}

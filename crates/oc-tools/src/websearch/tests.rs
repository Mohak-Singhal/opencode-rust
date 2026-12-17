use super::*;
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod more;
mod more2;
// ---------- fakes ----------
#[derive(Default)]
struct FakeStore {
    kv: Mutex<HashMap<String, Value>>,
    keys: Mutex<HashMap<String, String>>,
}

#[async_trait]
impl WebSearchStore for FakeStore {
    async fn kv_get(&self, key: &str) -> Option<Value> {
        self.kv.lock().get(key).cloned()
    }
    async fn kv_set(&self, key: &str, value: Value) {
        self.kv.lock().insert(key.into(), value);
    }
    async fn kv_remove(&self, key: &str) {
        self.kv.lock().remove(key);
    }
    async fn api_key(&self, integration_id: &str) -> Option<String> {
        self.keys.lock().get(integration_id).cloned()
    }
}

struct Fake {
    id: String,
    name: String,
    calls: Mutex<Vec<String>>,
    failure: Mutex<Option<ProviderError>>,
    empty: bool,
}

impl Fake {
    fn new(id: &str) -> Arc<Fake> {
        Arc::new(Fake {
            id: id.into(),
            name: id.to_uppercase(),
            calls: Mutex::new(vec![]),
            failure: Mutex::new(None),
            empty: false,
        })
    }
    fn fail(&self, error: Option<ProviderError>) {
        *self.failure.lock() = error;
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().clone()
    }
}

#[async_trait]
impl SearchProvider for Fake {
    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.id.clone(),
            name: self.name.clone(),
        }
    }
    async fn execute(&self, query: &str) -> Result<Vec<SearchResult>, ProviderError> {
        self.calls.lock().push(query.into());
        if let Some(error) = self.failure.lock().clone() {
            return Err(error);
        }
        if self.empty {
            return Ok(vec![]);
        }
        Ok(vec![SearchResult {
            url: format!("https://{}.example.com", self.id),
            title: Some(query.into()),
            content: Some(format!("{}: {query}", self.id)),
            published: None,
        }])
    }
}

fn http_error(status: u16, retry_after: Option<&str>) -> ProviderError {
    ProviderError::status(
        status,
        "POST",
        "https://example.com",
        retry_after.map(str::to_string),
    )
}

fn limited() -> ProviderError {
    http_error(429, None)
}

struct Harness {
    service: WebSearch,
    store: Arc<FakeStore>,
    clock: Arc<Mutex<f64>>,
}

impl Harness {
    fn new() -> Self {
        let store = Arc::new(FakeStore::default());
        let service = WebSearch::empty(store.clone());
        let clock = Arc::new(Mutex::new(0.0));
        let c = clock.clone();
        service.set_clock(move || *c.lock());
        Harness {
            service,
            store,
            clock,
        }
    }
    fn register(&self, id: &str) -> Arc<Fake> {
        let fake = Fake::new(id);
        self.service.add_provider(fake.clone());
        fake
    }
    fn advance(&self, ms: f64) {
        *self.clock.lock() += ms;
    }
    async fn q(&self, query: &str) -> Result<Response, WebSearchError> {
        self.service.query(query, None, None, &|_| {}).await
    }
    async fn qs(&self, query: &str, session: &str) -> Result<Response, WebSearchError> {
        self.service
            .query(query, None, Some(session), &|_| {})
            .await
    }
    async fn id(&self, query: &str) -> String {
        self.q(query).await.unwrap().provider_id
    }
}

fn request_provider(error: &WebSearchError) -> &str {
    match error {
        WebSearchError::Request { provider_id, .. } => provider_id,
        other => panic!("expected request error, got {other:?}"),
    }
}

fn json_str(s: &str) -> Value {
    Value::String(s.into())
}

fn take(fake: Arc<Fake>) -> Fake {
    Arc::try_unwrap(fake).ok().unwrap()
}

// ---------- providers over HTTP ----------
#[derive(Debug, Clone)]
struct Recorded {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

struct MockServer {
    url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

async fn mock(status: u16, body: String, extra_headers: &'static str) -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let recorded = recorded.clone();
            let body = body.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buffer[..pos]).to_string();
                        let length = head
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        buffer.drain(..pos + 4);
                        break (head, length);
                    }
                };
                while buffer.len() < length {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                }
                let mut lines = head.lines();
                let path = lines
                    .next()
                    .unwrap_or("")
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let headers = lines
                    .filter_map(|l| {
                        l.split_once(':')
                            .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
                    })
                    .collect();
                recorded.lock().push(Recorded {
                    path,
                    headers,
                    body: serde_json::from_slice(&buffer).unwrap_or(Value::Null),
                });
                let response = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n{extra_headers}\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    MockServer { url, requests }
}

fn ua() -> Arc<RwLock<String>> {
    Arc::new(RwLock::new("opencode/test/1.0/opencode".into()))
}

fn exa_body() -> String {
    let payload = serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"content": [{
            "type": "text",
            "text": "Title: Effect\nURL: https://effect.website\nPublished: 2026-07-25T00:00:00.000Z\nAuthor: N/A\nHighlights:\nEffect documentation",
            "_meta": {"searchTime": 123}
        }]}
    });
    format!("event: message\ndata: {payload}\n\n")
}

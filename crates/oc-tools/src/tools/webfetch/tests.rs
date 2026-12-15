use super::*;

#[test]
fn mime_rules() {
    assert_eq!(mime_from("Text/HTML; charset=utf-8"), "text/html");
    assert!(is_image_attachment("image/png"));
    assert!(!is_image_attachment("image/svg+xml"));
    assert!(is_textual_mime(""));
    assert!(is_textual_mime("application/ld+json"));
    assert!(!is_textual_mime("application/pdf"));
    assert_eq!(convert("<p>hi</p>", "text/plain", "markdown"), "<p>hi</p>");
    assert_eq!(
        convert("<p>hi <b>x</b></p>", "text/html", "markdown"),
        "hi **x**"
    );
    assert_eq!(
        convert("<p>hi<script>x</script></p>", "text/html", "text"),
        "hi"
    );
}

#[tokio::test]
async fn fetches_from_local_server() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        for _ in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let response = if request.starts_with("GET /html") {
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 17\r\nconnection: close\r\n\r\n<h1>Title</h1>   "
            } else if request.starts_with("GET /img") {
                "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            };
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let tool = WebFetchTool::new();
    let allow = |_: String| -> BoxFuture<'static, Result<(), PermissionError>> {
        Box::pin(async { Ok(()) })
    };
    let (body, ct) = tool
        .fetch(&allow, &format!("http://{addr}/html"), "markdown")
        .await
        .unwrap();
    assert_eq!(
        convert(&String::from_utf8_lossy(&body), &ct, "markdown"),
        "# Title"
    );
    let image = tool
        .fetch(&allow, &format!("http://{addr}/img"), "markdown")
        .await
        .unwrap_err();
    assert_eq!(
        message(image),
        "Unsupported fetched image content type: image/png"
    );
    let url = format!("http://{addr}/missing");
    let missing = tool.fetch(&allow, &url, "markdown").await.unwrap_err();
    assert_eq!(
        message(missing),
        format!("StatusCode: non 2xx status code (404 GET {url})")
    );
}

fn message(error: FetchError) -> String {
    match error {
        FetchError::Message(message) => message,
        FetchError::Permission(error) => format!("{error:?}"),
    }
}

/// A local server answering each request with `respond(path)`; returns its address and the
/// paths it was asked for.
async fn serve(
    respond: impl Fn(&str) -> String + Send + Sync + 'static,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let paths = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = request.split(' ').nth(1).unwrap_or("").to_string();
            paths.lock().unwrap().push(path.clone());
            let _ = socket.write_all(respond(&path).as_bytes()).await;
        }
    });
    (addr, seen)
}

fn redirect(status: u16, location: &str) -> String {
    format!(
        "HTTP/1.1 {status} Moved\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    )
}

// tool-webfetch.test.ts "follows redirects, checking each target against the rules without asking"
#[tokio::test]
async fn follows_redirects_checking_each_target() {
    let (addr, seen) = serve(|path| {
        if path == "/start" {
            redirect(302, "/target")
        } else {
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok".into()
        }
    })
    .await;
    let checks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = checks.clone();
    let check = move |url: String| -> BoxFuture<'static, Result<(), PermissionError>> {
        recorded.lock().unwrap().push(url);
        Box::pin(async { Ok(()) })
    };
    let tool = WebFetchTool::new();
    let (body, _) = tool
        .fetch(&check, &format!("http://{addr}/start"), "text")
        .await
        .unwrap();
    assert_eq!(body, b"ok");
    assert_eq!(
        *checks.lock().unwrap(),
        vec![format!("http://{addr}/target")]
    );
    assert_eq!(*seen.lock().unwrap(), vec!["/start", "/target"]);
}

// tool-webfetch.test.ts "stops at a redirect target the rules deny"
#[tokio::test]
async fn stops_at_a_redirect_target_the_rules_deny() {
    let target = "http://169.254.169.254/latest/meta-data";
    let (addr, seen) = serve(move |_| redirect(302, target)).await;
    let deny = |_: String| -> BoxFuture<'static, Result<(), PermissionError>> {
        Box::pin(async {
            Err(PermissionError::Blocked {
                message: "Permission denied: webfetch".into(),
            })
        })
    };
    let error = WebFetchTool::new()
        .fetch(&deny, &format!("http://{addr}/start"), "text")
        .await
        .unwrap_err();
    assert!(
        matches!(error, FetchError::Permission(PermissionError::Blocked { ref message }) if message == "Permission denied: webfetch")
    );
    assert_eq!(*seen.lock().unwrap(), vec!["/start"]);
}

// tool-webfetch.test.ts "rejects redirects to non-HTTP schemes and endless redirect chains"
#[tokio::test]
async fn rejects_non_http_redirects_and_endless_chains() {
    let checks = std::sync::Arc::new(std::sync::Mutex::new(0));
    let counted = checks.clone();
    let check = move |_: String| -> BoxFuture<'static, Result<(), PermissionError>> {
        *counted.lock().unwrap() += 1;
        Box::pin(async { Ok(()) })
    };
    let (addr, _) = serve(|_| redirect(301, "file:///etc/passwd")).await;
    let error = WebFetchTool::new()
        .fetch(&check, &format!("http://{addr}/a"), "text")
        .await
        .unwrap_err();
    assert_eq!(message(error), "URL must use http:// or https://");
    assert_eq!(*checks.lock().unwrap(), 0);

    let (addr, seen) = serve(|path| redirect(307, &format!("{path}x"))).await;
    let error = WebFetchTool::new()
        .fetch(&check, &format!("http://{addr}/a"), "text")
        .await
        .unwrap_err();
    assert_eq!(
        message(error),
        format!("Too many redirects (more than {MAX_REDIRECTS})")
    );
    assert_eq!(seen.lock().unwrap().len(), MAX_REDIRECTS + 1);
}

#[test]
fn save_permission_is_site_scoped_not_global() {
    assert_eq!(
        permission_site("https://example.com/path?query=1"),
        ["https://example.com", "https://example.com/*"]
    );
    assert_eq!(
        permission_site("https://example.com:8443/page"),
        ["https://example.com:8443", "https://example.com:8443/*"]
    );
    assert_eq!(
        permission_site("http://example.com/a"),
        ["http://example.com", "http://example.com/*"]
    );
    assert_eq!(
        permission_site("https://example.com@other.invalid/path"),
        ["https://example.com@other.invalid/path"]
    );
    assert_eq!(permission_site("https://*"), Vec::<String>::new());
    assert_eq!(
        permission_site("https://example.com/pa?th"),
        ["https://example.com", "https://example.com/*"]
    );
}

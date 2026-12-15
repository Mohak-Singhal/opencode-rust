//! Outbound HTTP types and the `HttpClient` trait (extracted from
//! `host.rs`; re-exported at `host::`).

use futures::future::BoxFuture;

/// An outbound HTTP request (used by the `fetch` extension and OpenAPI tools).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Option<std::time::Duration>,
}

/// A fully buffered HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// Final URL after redirects.
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub redirected: bool,
    /// Header names lowercased, in response order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A response body as it arrives: chunks, or the error that ended it (a program sees it as `Error: <message>`).
pub type BodyStream = futures::stream::BoxStream<'static, Result<Vec<u8>, String>>;

/// An HTTP response whose body is still arriving (the `fetch` extension's responses since 2.3.0).
pub struct HttpStreamingResponse {
    /// Final URL after redirects.
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub redirected: bool,
    /// Header names lowercased, in response order.
    pub headers: Vec<(String, String)>,
    /// Dropping it cancels the body.
    pub body: BodyStream,
}

impl From<HttpResponse> for HttpStreamingResponse {
    fn from(response: HttpResponse) -> HttpStreamingResponse {
        let body = response.body;
        let chunks: Vec<Result<Vec<u8>, String>> = if body.is_empty() {
            Vec::new()
        } else {
            vec![Ok(body)]
        };
        HttpStreamingResponse {
            url: response.url,
            status: response.status,
            status_text: response.status_text,
            redirected: response.redirected,
            headers: response.headers,
            body: Box::pin(futures::stream::iter(chunks)),
        }
    }
}

/// The host's HTTP transport. Errors are the message a program sees (thrown as a `TypeError`, like `fetch`).
pub trait HttpClient: Send + Sync {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>>;

    /// Sends a request and returns once the response head arrives; the body streams after. The default buffers the
    /// body with [`HttpClient::send`] and streams it as one chunk.
    fn send_streaming(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'static, Result<HttpStreamingResponse, String>> {
        let sent = self.send(request);
        Box::pin(async move { sent.await.map(HttpStreamingResponse::from) })
    }
}

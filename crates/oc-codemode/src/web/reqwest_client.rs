//! [`ReqwestClient`], the `reqwest`-backed [`HttpClient`](crate::host::HttpClient).

use futures::StreamExt;
use futures::future::BoxFuture;

use crate::host::{BodyStream, HttpClient, HttpRequest, HttpResponse, HttpStreamingResponse};

/// An [`HttpClient`] backed by `reqwest`.
pub struct ReqwestClient {
    client: reqwest::Client,
}

impl ReqwestClient {
    pub fn new() -> Self {
        ReqwestClient {
            client: oc_util::http::client(),
        }
    }
    pub fn with_client(client: reqwest::Client) -> Self {
        ReqwestClient { client }
    }
    /// A client that returns redirects instead of following them (`redirect: "manual"`), for the `fetch` extension,
    /// which follows them itself.
    pub fn manual() -> Self {
        let client = oc_util::http::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        ReqwestClient { client }
    }
}

impl Default for ReqwestClient {
    fn default() -> Self {
        Self::new()
    }
}

fn reqwest_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "The operation timed out.".to_string()
    } else {
        e.to_string()
    }
}

/// Sends a request and returns the response head: `(response, url, redirected, headers)`.
async fn send_head(
    client: reqwest::Client,
    request: HttpRequest,
) -> Result<(reqwest::Response, String, bool, Vec<(String, String)>), String> {
    let method = reqwest::Method::from_bytes(request.method.as_bytes())
        .map_err(|_| format!("'{}' is not a valid HTTP method.", request.method))?;
    let mut builder = client.request(method, &request.url);
    for (k, v) in &request.headers {
        builder = builder.header(k, v);
    }
    if let Some(body) = request.body {
        builder = builder.body(body);
    }
    // The timeout covers the body too.
    if let Some(t) = request.timeout {
        builder = builder.timeout(t);
    }
    let response = builder.send().await.map_err(reqwest_error)?;
    let url = response.url().to_string();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let redirected =
        url != request.url && url.trim_end_matches('/') != request.url.trim_end_matches('/');
    Ok((response, url, redirected, headers))
}

impl HttpClient for ReqwestClient {
    fn send(&self, request: HttpRequest) -> BoxFuture<'static, Result<HttpResponse, String>> {
        let client = self.client.clone();
        Box::pin(async move {
            let (response, url, redirected, headers) = send_head(client, request).await?;
            let status = response.status();
            let body = response.bytes().await.map_err(reqwest_error)?;
            Ok(HttpResponse {
                url,
                status: status.as_u16(),
                status_text: status.canonical_reason().unwrap_or("").to_string(),
                redirected,
                headers,
                body: body.to_vec(),
            })
        })
    }

    fn send_streaming(
        &self,
        request: HttpRequest,
    ) -> BoxFuture<'static, Result<HttpStreamingResponse, String>> {
        let client = self.client.clone();
        Box::pin(async move {
            let (response, url, redirected, headers) = send_head(client, request).await?;
            let status = response.status();
            let body: BodyStream = Box::pin(
                response
                    .bytes_stream()
                    .map(|chunk| chunk.map(|bytes| bytes.to_vec()).map_err(reqwest_error)),
            );
            Ok(HttpStreamingResponse {
                url,
                status: status.as_u16(),
                status_text: status.canonical_reason().unwrap_or("").to_string(),
                redirected,
                headers,
                body,
            })
        })
    }
}

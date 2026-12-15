//! Executing media calls: buffered and streamed responses, body reads and downloads.

use super::protocol::{MediaResponse, MediaStreamResponse};
use super::request::MediaCall;
use crate::error::TimeoutScope;
use crate::error::{AIError, HttpContext, TransportOperation, http_failure, http_status_message};
use futures::StreamExt;
use indexmap::IndexMap;

fn reqwest_message(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(s) = source {
        let text = s.to_string();
        if !message.contains(&text) {
            message = format!("{message}: {text}");
        }
        source = s.source();
    }
    message
}

/// `RequestExecutor.execute`: send, read the whole body, and classify a status of 400 or more.
pub async fn execute(client: &reqwest::Client, call: &MediaCall) -> Result<MediaResponse, AIError> {
    let method =
        reqwest::Method::from_bytes(call.method.as_bytes()).unwrap_or(reqwest::Method::POST);
    let (client, certified) =
        crate::route::transport::certified(client, call.tls.as_ref(), &call.url)?;
    let mut builder = client.request(method, &call.url);
    for (k, v) in &call.headers {
        builder = builder.header(k, v);
    }
    for (k, v) in oc_util::trace::headers() {
        builder = builder.header(k, v);
    }
    if let Some((body, content_type)) = &call.body {
        builder = builder.body(body.clone());
        if let Some(content_type) = content_type
            && !call.headers.contains_key("content-type")
        {
            builder = builder.header("content-type", content_type);
        }
    }
    let started = tokio::time::Instant::now();
    let send = builder.send();
    let response = match call.timeouts.header {
        Some(limit) => match tokio::time::timeout(limit, send).await {
            Ok(response) => response,
            Err(_) => {
                return Err(AIError::transport(
                    TransportOperation::Request,
                    "Timed out waiting for response headers",
                    Some("Timeout"),
                    Some(&call.url),
                )
                .with_timeout_scope(call.timeouts.headers_scope));
            }
        },
        None => send.await,
    };
    let response = response.map_err(|e| {
        let mut error = crate::route::transport::send_error(&e, &call.url);
        error.cause = None;
        error
    })?;
    if certified && oc_util::http::is_redirect(response.status().as_u16(), response.headers()) {
        return Err(crate::route::transport::redirect_error(&call.url));
    }
    let status = response.status().as_u16();
    let url = response.url().to_string();
    let mut headers = IndexMap::new();
    for (name, value) in response.headers() {
        headers.insert(
            name.as_str().to_lowercase(),
            String::from_utf8_lossy(value.as_bytes()).into_owned(),
        );
    }
    let http = HttpContext {
        url: url.clone(),
        status,
        headers: headers.clone(),
    };
    if status >= 400 {
        let text = read_body(response, &call.timeouts, started, &http)
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        let message = http_status_message(status, text.as_deref());
        return Err(http_failure(
            message,
            Some(&url),
            Some(status),
            &headers,
            text,
        ));
    }
    let body = read_body(response, &call.timeouts, started, &http).await?;
    Ok(MediaResponse { http, body })
}

/// Send a prepared media request and expose successful response chunks incrementally.
/// Error responses are still buffered so callers receive the same provider error context as `execute`.
pub async fn execute_stream(
    client: &reqwest::Client,
    call: &MediaCall,
) -> Result<MediaStreamResponse, AIError> {
    let method =
        reqwest::Method::from_bytes(call.method.as_bytes()).unwrap_or(reqwest::Method::POST);
    let (client, certified) =
        crate::route::transport::certified(client, call.tls.as_ref(), &call.url)?;
    let mut builder = client.request(method, &call.url);
    for (key, value) in &call.headers {
        builder = builder.header(key, value);
    }
    for (key, value) in oc_util::trace::headers() {
        builder = builder.header(key, value);
    }
    if let Some((body, content_type)) = &call.body {
        builder = builder.body(body.clone());
        if let Some(content_type) = content_type
            && !call.headers.contains_key("content-type")
        {
            builder = builder.header("content-type", content_type);
        }
    }
    let send = builder.send();
    let response = match call.timeouts.header {
        Some(limit) => tokio::time::timeout(limit, send).await.map_err(|_| {
            AIError::transport(
                TransportOperation::Request,
                "Timed out waiting for response headers",
                Some("Timeout"),
                Some(&call.url),
            )
            .with_timeout_scope(call.timeouts.headers_scope)
        })?,
        None => send.await,
    }
    .map_err(|error| {
        let mut out = crate::route::transport::send_error(&error, &call.url);
        out.cause = None;
        out
    })?;
    if certified && oc_util::http::is_redirect(response.status().as_u16(), response.headers()) {
        return Err(crate::route::transport::redirect_error(&call.url));
    }
    let status = response.status().as_u16();
    let url = response.url().to_string();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_ascii_lowercase(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect::<IndexMap<_, _>>();
    let http = HttpContext {
        url: url.clone(),
        status,
        headers: headers.clone(),
    };
    if status >= 400 {
        let text = response
            .bytes()
            .await
            .ok()
            .map(|body| String::from_utf8_lossy(&body).into_owned());
        return Err(http_failure(
            http_status_message(status, text.as_deref()),
            Some(&url),
            Some(status),
            &headers,
            text,
        ));
    }
    let mut chunks = response.bytes_stream();
    let timeouts = call.timeouts;
    let started = tokio::time::Instant::now();
    let stream_http = http.clone();
    let body = async_stream::try_stream! {
        let deadline = timeouts.total.map(|limit| started + limit);
        loop {
            let next = async {
                let item = match timeouts.chunk {
                    Some(limit) => tokio::time::timeout(limit, chunks.next()).await
                        .map_err(|_| AIError::transport(TransportOperation::Read, "Timed out waiting for response data", Some("Timeout"), Some(&stream_http.url)).with_http(Some(stream_http.clone())))?,
                    None => chunks.next().await,
                };
                Ok::<_, AIError>(item)
            };
            let next = match deadline {
                Some(deadline) => match tokio::time::timeout_at(deadline, next).await {
                    Ok(item) => item,
                    Err(_) => Err(AIError::transport(TransportOperation::Read, "Timed out waiting for the response to complete", Some("Timeout"), Some(&stream_http.url)).with_http(Some(stream_http.clone()))),
                },
                None => next.await,
            };
            let item = next?;
            match item {
                Some(Ok(bytes)) => yield bytes,
                Some(Err(error)) => Err(AIError::transport(TransportOperation::Read, format!("Connection lost while reading the response: {}", reqwest_message(&error)), Some("TransportError"), Some(&stream_http.url)).with_http(Some(stream_http.clone())))?,
                None => break,
            }
        }
    }.boxed();
    Ok(MediaStreamResponse { http, body })
}

/// Reads a whole response body behind the chunk and whole-request limits (`withBodyTimeouts`), so a body that stalls
/// fails cleanly.
async fn read_body(
    mut response: reqwest::Response,
    timeouts: &crate::route::transport::Timeouts,
    started: tokio::time::Instant,
    http: &HttpContext,
) -> Result<bytes::Bytes, AIError> {
    let timeout = |message: &str, scope: TimeoutScope| {
        AIError::transport(
            TransportOperation::Read,
            message,
            Some("Timeout"),
            Some(&http.url),
        )
        .with_http(Some(http.clone()))
        .with_timeout_scope(scope)
    };
    let deadline = timeouts.total.map(|t| started + t);
    let mut body = bytes::BytesMut::new();
    loop {
        let next = async {
            match timeouts.chunk {
                Some(limit) => tokio::time::timeout(limit, response.chunk())
                    .await
                    .map_err(|_| {
                        timeout("Timed out waiting for response data", TimeoutScope::Chunk)
                    }),
                None => Ok(response.chunk().await),
            }
        };
        let item = match deadline {
            Some(deadline) => tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(timeout(
                        "Timed out waiting for the response to complete",
                        TimeoutScope::Total,
                    ));
                }
                item = next => item?,
            },
            None => next.await?,
        };
        match item {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => return Ok(body.freeze()),
            Err(e) => {
                return Err(AIError::transport(
                    TransportOperation::Read,
                    format!(
                        "Connection lost while reading the response: {}",
                        reqwest_message(&e)
                    ),
                    Some("TransportError"),
                    Some(&http.url),
                )
                .with_http(Some(http.clone())));
            }
        }
    }
}

/// `Media.download`: GET a `url` asset through the executor, with the default limits.
pub async fn download(
    client: &reqwest::Client,
    url: &str,
    headers: Option<&IndexMap<String, String>>,
) -> Result<Vec<u8>, AIError> {
    download_with(
        client,
        url,
        headers,
        crate::route::transport::Timeouts::from_http(None),
    )
    .await
}

/// [`download`] under a request's limits (`RequestExecutor.withTimeout(execute, timeout)`).
pub async fn download_with(
    client: &reqwest::Client,
    url: &str,
    headers: Option<&IndexMap<String, String>>,
    timeouts: crate::route::transport::Timeouts,
) -> Result<Vec<u8>, AIError> {
    let call = MediaCall {
        method: "GET".into(),
        url: url.to_string(),
        headers: headers
            .map(crate::route::normalize_headers)
            .unwrap_or_default(),
        body: None,
        tls: None,
        timeouts,
    };
    let response = execute(client, &call).await?;
    Ok(response.body.to_vec())
}

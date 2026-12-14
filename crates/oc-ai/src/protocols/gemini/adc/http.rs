//! The gaxios-shaped HTTP layer the clients share: requests, responses, errors and JSON accessors.

use super::{LIBRARY_VERSION, NODE_VERSION};
use serde_json::Value;
use std::time::Duration;

/// A gaxios request.
pub(crate) struct Request {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Body>,
    /// `RETRY_CONFIG` (`retry: true`, every method retried); otherwise only `no_response_retries`
    /// with gaxios' default methods (GET, HEAD, PUT, OPTIONS, DELETE).
    pub retry: bool,
    pub no_response_retries: Option<u32>,
    pub timeout: Option<Duration>,
}

pub(crate) enum Body {
    Form(Vec<(String, String)>),
    Json(Value),
}

impl Request {
    pub fn new(method: reqwest::Method, url: impl Into<String>) -> Request {
        Request {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            retry: false,
            no_response_retries: None,
            timeout: None,
        }
    }
    pub fn retry(mut self) -> Request {
        self.retry = true;
        self
    }
    pub fn header(mut self, name: &str, value: impl Into<String>) -> Request {
        let name = name.to_ascii_lowercase();
        self.headers.retain(|(k, _)| *k != name);
        self.headers.push((name, value.into()));
        self
    }
    pub fn form(mut self, fields: Vec<(String, String)>) -> Request {
        self.body = Some(Body::Form(fields));
        self
    }
    pub fn json(mut self, value: Value) -> Request {
        self.body = Some(Body::Json(value));
        self
    }
}

/// A gaxios response: `data` is the parsed JSON body, else the text.
pub(crate) struct Response {
    pub headers: reqwest::header::HeaderMap,
    pub data: Value,
}

/// A `GaxiosError` (`status` and `data` when there was a response).
#[derive(Debug)]
pub(crate) struct GaxiosError {
    pub message: String,
    pub status: Option<u16>,
    pub data: Option<Value>,
}

impl std::fmt::Display for GaxiosError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn parse_data(text: String) -> Value {
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

pub(super) fn form_encode(fields: &[(String, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish()
}

/// `transporter.request(opts)` with gaxios' retry rules (delays 100 ms, 500 ms, 1.5 s).
pub(crate) async fn send(
    http: &reqwest::Client,
    request: &Request,
) -> Result<Response, GaxiosError> {
    let retries = if request.retry || request.no_response_retries.is_some() {
        3
    } else {
        0
    };
    let no_response_retries = request.no_response_retries.unwrap_or(2);
    let method_retried = request.retry
        || ["GET", "HEAD", "PUT", "OPTIONS", "DELETE"].contains(&request.method.as_str());
    let mut attempt = 0u32;
    loop {
        let mut builder = http.request(request.method.clone(), &request.url);
        let mut has_user_agent = false;
        let mut has_api_client = false;
        for (k, v) in &request.headers {
            has_user_agent |= k == "user-agent";
            has_api_client |= k == "x-goog-api-client";
            builder = builder.header(k.as_str(), v.as_str());
        }
        if !has_api_client {
            builder = builder.header("x-goog-api-client", format!("gl-node/{NODE_VERSION}"));
        }
        if !has_user_agent {
            builder = builder.header(
                "user-agent",
                format!("google-api-nodejs-client/{LIBRARY_VERSION}"),
            );
        }
        match &request.body {
            Some(Body::Form(fields)) => {
                builder = builder
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(form_encode(fields))
            }
            Some(Body::Json(value)) => {
                if !request.headers.iter().any(|(k, _)| k == "content-type") {
                    builder = builder.header("content-type", "application/json");
                }
                builder = builder.body(value.to_string());
            }
            None => {}
        }
        if let Some(timeout) = request.timeout {
            builder = builder.timeout(timeout);
        }
        let error = match builder.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let headers = response.headers().clone();
                let text = response.text().await.unwrap_or_default();
                let data = parse_data(text);
                if (200..300).contains(&status) {
                    return Ok(Response { headers, data });
                }
                GaxiosError {
                    message: format!("Request failed with status code {status}"),
                    status: Some(status),
                    data: Some(data),
                }
            }
            Err(e) => GaxiosError {
                message: e.to_string(),
                status: None,
                data: None,
            },
        };
        let retryable = method_retried
            && attempt < retries
            && match error.status {
                Some(s) => {
                    (100..200).contains(&s) || s == 408 || s == 429 || (500..600).contains(&s)
                }
                None => attempt < no_response_retries,
            };
        if !retryable {
            return Err(error);
        }
        let delay = if attempt == 0 {
            100.0
        } else {
            (2f64.powi(attempt as i32) - 1.0) / 2.0 * 1000.0
        };
        attempt += 1;
        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
    }
}

/// `getErrorFromOAuthErrorResponse`.
pub(crate) fn oauth_error(error: GaxiosError) -> String {
    match error.data.as_ref().filter(|_| error.status.is_some()) {
        Some(data) => {
            let code = data
                .get("error")
                .map(js_string)
                .unwrap_or_else(|| "undefined".into());
            let mut message = format!("Error code {code}");
            if let Some(d) = data.get("error_description") {
                message.push_str(&format!(": {}", js_string(d)));
            }
            if let Some(u) = data.get("error_uri") {
                message.push_str(&format!(" - {}", js_string(u)));
            }
            message
        }
        None => error.message,
    }
}

pub(crate) fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// `originalOrCamelOptions(obj).get(key)`: the snake_case key, else its camelCase form (`??`).
pub(crate) fn opt<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    let get = |k: &str| obj.get(k).filter(|v| !v.is_null());
    get(key).or_else(|| {
        let mut camel = String::new();
        let mut upper = false;
        let chars: Vec<char> = key.chars().collect();
        for (i, c) in chars.iter().enumerate() {
            if *c == '_' && chars.get(i + 1).is_some_and(|n| *n != '_') {
                upper = true;
            } else if upper {
                camel.extend(c.to_uppercase());
                upper = false;
            } else {
                camel.push(*c);
            }
        }
        get(&camel)
    })
}

/// A JS truthy string value.
pub(crate) fn opt_str(obj: &Value, key: &str) -> Option<String> {
    opt(obj, key).map(js_string).filter(|s| !s.is_empty())
}

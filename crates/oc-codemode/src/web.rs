//! The `fetch` extension (core's `codemode/fetch.ts`): a host-provided outbound HTTP capability with a 30 s timeout.
//! Since 2.3.0 (#63436) the response streams like Bun's (`Extension.StreamingResponse`, converted by the VM's
//! `runtime/extensions.ts`): `{ url, status, statusText, ok, headers, redirected, body, bodyUsed, text(), json(),
//! bytes(), arrayBuffer() }`, where `headers` is a real `Headers`, `body` is `null` (HEAD, 204, 205, 304) or a stream
//! (`locked`, `cancel()`, `getReader()` → `{ read, cancel, releaseLock }`, `for await`), and the whole-body readers
//! consume it once. The host may check each request first (core asserts the `webfetch`
//! permission); a rejection rejects the program's promise and nothing is sent. URLs with credentials are refused, the
//! `#fragment` is dropped before any check, and redirects are followed here (up to 20, one 30 s deadline for the whole
//! chain) so the host can check each target against the same rules (#60502, #61701, #62373).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use crate::host::{
    HostCall, HostFunction, HostValue, HttpClient, HttpRequest, HttpStreamingResponse,
    SimpleExtension,
};

mod body;
mod reqwest_client;

use body::{response_value, transport_error, type_error};
pub use reqwest_client::ReqwestClient;

pub const TIMEOUT_MS: u64 = 30_000;

/// Checks a `fetch` call before anything is sent: `(url, args)`, where `url` is `String(input)` without its
/// `#fragment`. An `Err` is the rejection the program sees.
pub type Authorize =
    Arc<dyn Fn(String, Vec<HostValue>) -> BoxFuture<'static, Result<(), HostValue>> + Send + Sync>;

/// Dispatches an authorized in-process `opencode://` request through the local API router.
pub type ApiFetch = Arc<
    dyn Fn(HttpRequest) -> BoxFuture<'static, Result<HttpStreamingResponse, HostValue>>
        + Send
        + Sync,
>;

/// Checks each redirect before it is followed: `(next, args, url)`, the target without its fragment, the call's
/// arguments and the URL the program fetched. An `Err` is the rejection the program sees.
pub type CheckRedirect = Arc<
    dyn Fn(String, Vec<HostValue>, String) -> BoxFuture<'static, Result<(), HostValue>>
        + Send
        + Sync,
>;

/// Redirects followed before a fetch fails.
pub const MAX_REDIRECTS: usize = 20;
const REDIRECT_STATUSES: [u16; 5] = [301, 302, 303, 307, 308];

/// The `fetch` extension exposing `fetch`, without a permission check.
pub fn extension(client: Arc<dyn HttpClient>) -> Arc<dyn crate::host::Extension> {
    extension_with(client, None)
}

/// The `fetch` extension, checking each call with `authorize` after the `file:` refusal.
pub fn extension_with(
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
) -> Arc<dyn crate::host::Extension> {
    extension_checked(client, authorize, None)
}

/// The `fetch` extension, checking each call with `authorize` and each redirect target with `check_redirect`.
/// Redirects are followed here, so `client` must not follow them itself (see [`ReqwestClient::manual`]).
pub fn extension_checked(
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
    check_redirect: Option<CheckRedirect>,
) -> Arc<dyn crate::host::Extension> {
    extension_api(client, authorize, check_redirect, None)
}

/// [`extension_checked`] where an `opencode:///api/...` request fails with `api_refusal` (the session's
/// `CodeModeApi.disabled` in a release build), or [`OPENCODE_UNAVAILABLE`] without one.
pub fn extension_api(
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
    check_redirect: Option<CheckRedirect>,
    api_refusal: Option<String>,
) -> Arc<dyn crate::host::Extension> {
    extension_api_with_permission(client, authorize, check_redirect, api_refusal, None)
}

/// [`extension_api`] with the permission assertion used by an `opencode://` API call. The callback is run only after
/// the URL has passed the `opencode:///api/...` check, and before dispatch or a configured API refusal.
pub fn extension_api_with_permission(
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
    check_redirect: Option<CheckRedirect>,
    api_refusal: Option<String>,
    opencode_authorize: Option<Authorize>,
) -> Arc<dyn crate::host::Extension> {
    extension_api_with_api(
        client,
        authorize,
        check_redirect,
        api_refusal,
        opencode_authorize,
        None,
    )
}

/// [`extension_api_with_permission`] with an in-process API dispatcher enabled.
pub fn extension_api_with_api(
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
    check_redirect: Option<CheckRedirect>,
    api_refusal: Option<String>,
    opencode_authorize: Option<Authorize>,
    opencode_fetch: Option<ApiFetch>,
) -> Arc<dyn crate::host::Extension> {
    let fetch = Fetch {
        client,
        authorize,
        check_redirect,
        api_refusal,
        opencode_authorize,
        opencode_fetch,
    };
    Arc::new(SimpleExtension {
        name: "fetch".into(),
        globals: vec![("fetch".into(), Arc::new(fetch) as Arc<dyn HostFunction>)],
    })
}

/// `CodeModeApi.unavailable`: an `opencode://` request where no OpenCode API is provided.
pub const OPENCODE_UNAVAILABLE: &str = "opencode:// URLs are unavailable in this environment.";
/// `CodeModeApi.disabled`: what a session's `opencode://` request gets while the local-only `opencode_api` flag is
/// off, as in every release build (2.4.1, #65725).
pub const OPENCODE_DISABLED: &str = "opencode:// URLs are off. In a local or dev build, enable them with OPENCODE_FLAGS=opencode_api or \"experimental\": { \"opencode_api\": true }.";

/// `CodeModeApi.path(raw)`'s check: only `opencode:///api/...` is accepted, with no host and nothing outside `/api/`.
fn opencode_path_error(raw: &str, parsed: Option<&url::Url>) -> Option<HostValue> {
    let valid =
        raw.starts_with("opencode:///") && parsed.is_some_and(|u| u.path().starts_with("/api/"));
    (!valid).then(|| {
        HostValue::error(
            "TypeError",
            format!("Invalid opencode URI \"{raw}\": use opencode:///api/..., for example \"opencode:///api/session\"."),
        )
    })
}

struct Fetch {
    client: Arc<dyn HttpClient>,
    authorize: Option<Authorize>,
    check_redirect: Option<CheckRedirect>,
    api_refusal: Option<String>,
    opencode_authorize: Option<Authorize>,
    opencode_fetch: Option<ApiFetch>,
}

/// Rules match the URL, so `https://user@evil.com` would slip past a rule for `https://evil.com/*`.
fn has_credentials(url: &url::Url) -> bool {
    !url.username().is_empty() || url.password().is_some_and(|p| !p.is_empty())
}

impl HostFunction for Fetch {
    fn name(&self) -> &str {
        "fetch"
    }
    fn length(&self) -> usize {
        1
    }
    // Core's `fetch` is an `async` function.
    fn asynchronous(&self) -> bool {
        true
    }
    fn call(&self, args: Vec<HostValue>) -> HostCall {
        // Rules match the URL as written. The fragment is never sent, and would keep a rule for the exact URL from
        // matching.
        let input = string_of(args.first().unwrap_or(&HostValue::Undefined));
        let url = input.split('#').next().unwrap_or_default().to_string();
        let parsed = url::Url::parse(&url).ok();
        // `URL.parse(url)?.protocol === "file:"`: the host never reads local files for a program.
        if parsed.as_ref().is_some_and(|u| u.scheme() == "file") {
            return HostCall::Pending(Box::pin(async {
                Err(HostValue::error(
                    "Error",
                    "fetch cannot be used for filesystem access.",
                ))
            }));
        }
        if parsed.as_ref().is_some_and(has_credentials) {
            return HostCall::Pending(Box::pin(async {
                Err(HostValue::error(
                    "TypeError",
                    "fetch cannot be used with credentials in the URL.",
                ))
            }));
        }
        // `fetchOpencode`: the host supplies the `opencode api` shell permission separately from webfetch rules.
        if parsed.as_ref().is_some_and(|u| u.scheme() == "opencode") {
            if let Some(error) = opencode_path_error(&url, parsed.as_ref()) {
                return HostCall::Pending(Box::pin(async move { Err(error) }));
            }
            let authorize = self.opencode_authorize.clone();
            let refusal = self.api_refusal.clone();
            let dispatch = self.opencode_fetch.clone();
            return HostCall::Pending(Box::pin(async move {
                if let Some(authorize) = authorize {
                    authorize(url.clone(), args.clone()).await?;
                }
                if let Some(dispatch) = dispatch {
                    let mut args = args;
                    prepare_bun_file_body(&mut args).await?;
                    let mut request = build_request(&args)?;
                    request.url = url.clone();
                    let response = dispatch(request.clone()).await?;
                    return Ok(response_value(
                        HttpStreamingResponse {
                            url: request.url,
                            status: response.status,
                            status_text: response.status_text,
                            redirected: false,
                            headers: response.headers,
                            body: response.body,
                        },
                        &request.method,
                    ));
                }
                Err(HostValue::error(
                    "Error",
                    refusal.as_deref().unwrap_or(OPENCODE_UNAVAILABLE),
                ))
            }));
        }
        let client = self.client.clone();
        let authorize = self.authorize.clone();
        let check_redirect = self.check_redirect.clone();
        HostCall::Pending(Box::pin(async move {
            if let Some(authorize) = authorize {
                authorize(url.clone(), args.clone()).await?;
            }
            // Bun's fetch refuses a URL that does not parse (`fetch(undefined)`, a relative path).
            if parsed.is_none() {
                return Err(type_error("fetch() URL is invalid"));
            }
            let mut args = args;
            prepare_bun_file_body(&mut args).await?;
            let mut request = build_request(&args)?;
            let redirect = redirect_mode(&args);
            // One deadline covers the whole redirect chain and the body.
            let deadline = tokio::time::Instant::now() + Duration::from_millis(TIMEOUT_MS);
            let mut target = url.clone();
            let mut redirects = 0;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(transport_error("The operation timed out.".into()));
                }
                request.url = target.clone();
                request.timeout = Some(remaining);
                let mut response = client
                    .send_streaming(request.clone())
                    .await
                    .map_err(transport_error)?;
                let location = response
                    .headers
                    .iter()
                    .rev()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .map(|(_, v)| v.clone());
                let Some(location) =
                    location.filter(|_| REDIRECT_STATUSES.contains(&response.status))
                else {
                    response.url = target;
                    response.redirected = redirects > 0;
                    return Ok(response_value(response, &request.method));
                };
                // A "manual" redirect returns the redirect response itself, as Bun's and Node's fetch do.
                if redirect == RedirectMode::Manual {
                    response.url = target;
                    response.redirected = redirects > 0;
                    return Ok(response_value(response, &request.method));
                }
                // The redirect's body is discarded (cancelled) before the next hop.
                drop(std::mem::replace(
                    &mut response.body,
                    Box::pin(futures::stream::empty()),
                ));
                if redirect == RedirectMode::Error {
                    return Err(type_error(&format!(
                        "fetch got a redirect from {target} with redirect: \"error\"."
                    )));
                }
                if redirects >= MAX_REDIRECTS {
                    return Err(HostValue::error(
                        "Error",
                        format!("Too many redirects (more than {MAX_REDIRECTS})"),
                    ));
                }
                let mut next = url::Url::parse(&target)
                    .and_then(|base| base.join(&location))
                    .map_err(|_| {
                        HostValue::error(
                            "TypeError",
                            format!(
                                "{} cannot be parsed as a URL.",
                                crate::data::quote(&location)
                            ),
                        )
                    })?;
                if next.scheme() != "http" && next.scheme() != "https" {
                    return Err(HostValue::error(
                        "Error",
                        format!("fetch cannot follow a redirect to {}: URLs.", next.scheme()),
                    ));
                }
                if has_credentials(&next) {
                    return Err(HostValue::error(
                        "Error",
                        "fetch cannot follow a redirect with credentials in the URL.",
                    ));
                }
                next.set_fragment(None);
                if let Some(check) = &check_redirect {
                    check(next.to_string(), args.clone(), url.clone()).await?;
                }
                request = redirected(request, response.status, &target, &next);
                target = next.to_string();
                redirects += 1;
            }
        }))
    }
}

/// The request a browser sends after a redirect: 303, and 301/302 after a POST, become a GET without a body, and
/// credentials are not sent to another origin.
fn redirected(request: HttpRequest, status: u16, from: &str, to: &url::Url) -> HttpRequest {
    let method = request.method.to_uppercase();
    let to_get = if status == 303 {
        method != "HEAD"
    } else {
        (status == 301 || status == 302) && method == "POST"
    };
    let cross_origin = url::Url::parse(from)
        .map(|from| from.origin() != to.origin())
        .unwrap_or(true);
    let dropped: &[&str] = &[
        "content-type",
        "content-length",
        "content-encoding",
        "content-language",
        "content-location",
    ];
    let credentials: &[&str] = &["authorization", "cookie", "proxy-authorization"];
    let headers = request
        .headers
        .into_iter()
        .filter(|(name, _)| {
            let name = name.to_ascii_lowercase();
            !(to_get && dropped.contains(&name.as_str()))
                && !(cross_origin && credentials.contains(&name.as_str()))
        })
        .collect();
    HttpRequest {
        method: if to_get { "GET".into() } else { request.method },
        url: request.url,
        headers,
        body: if to_get { None } else { request.body },
        timeout: request.timeout,
    }
}
pub fn fetch_function(client: Arc<dyn HttpClient>) -> Arc<dyn HostFunction> {
    Arc::new(Fetch {
        client,
        authorize: None,
        check_redirect: None,
        api_refusal: None,
        opencode_authorize: None,
        opencode_fetch: None,
    })
}

fn string_of(value: &HostValue) -> String {
    match value {
        HostValue::String(s) | HostValue::Url(s) => s.clone(),
        HostValue::Number(n) => crate::number::to_string(*n),
        HostValue::Bool(b) => b.to_string(),
        HostValue::Null => "null".into(),
        HostValue::Undefined => "undefined".into(),
        _ => "[object Object]".into(),
    }
}

/// Upstream's `CodeModeBun.body` turns a BunFile body into a Blob. The host representation uses bytes plus the
/// file's declared MIME type, preserving the same payload and automatic Content-Type without exposing a local path.
async fn prepare_bun_file_body(args: &mut [HostValue]) -> Result<(), HostValue> {
    let Some(HostValue::Object(init)) = args.get_mut(1) else {
        return Ok(());
    };
    let Some(body_index) = init.iter().position(|(key, _)| key == "body") else {
        return Ok(());
    };
    let (bytes_method, content_type) = match &init[body_index].1 {
        HostValue::Object(fields) => {
            let method = fields
                .iter()
                .find(|(key, _)| key == "bytes")
                .map(|(_, value)| value.clone());
            let mime = fields
                .iter()
                .find(|(key, _)| key == "type")
                .map(|(_, value)| string_of(value));
            (method, mime)
        }
        _ => return Ok(()),
    };
    let Some(HostValue::Function(method)) = bytes_method else {
        return Ok(());
    };
    if method.name() != "BunFile.bytes" {
        return Ok(());
    }
    let bytes = match method.call(Vec::new()) {
        HostCall::Ready(result) => result?,
        HostCall::Pending(future) | HostCall::Block(future) => future.await?,
    };
    let (HostValue::Bytes(_) | HostValue::Buffer(_)) = bytes else {
        return Err(type_error("BunFile body did not produce bytes"));
    };
    init[body_index].1 = bytes;
    if let Some(content_type) = content_type.filter(|value| !value.is_empty()) {
        if let Some((_, headers)) = init.iter_mut().find(|(key, _)| key == "headers") {
            match headers {
                HostValue::Object(fields) if !fields.iter().any(|(key, _)| key.eq_ignore_ascii_case("content-type")) => {
                    fields.push(("content-type".into(), HostValue::String(content_type)));
                }
                HostValue::Array(pairs) => {
                    if !pairs.iter().any(|pair| matches!(pair, HostValue::Array(fields) if fields.first().is_some_and(|key| string_of(key).eq_ignore_ascii_case("content-type")))) {
                        pairs.push(HostValue::Array(vec![HostValue::String("content-type".into()), HostValue::String(content_type)]));
                    }
                }
                HostValue::Headers(fields)
                    if !fields.iter().any(|(key, _)| key.eq_ignore_ascii_case("content-type")) => {
                        fields.push(("content-type".into(), content_type));
                    }
                _ => {}
            }
        } else {
            init.push((
                "headers".into(),
                HostValue::Object(vec![(
                    "content-type".into(),
                    HostValue::String(content_type),
                )]),
            ));
        }
    }
    Ok(())
}

/// `init.redirect`: whether the call follows redirects itself (#69042). Anything but the two
/// literal strings behaves like `"follow"`, as in Bun.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirectMode {
    Follow,
    Manual,
    Error,
}

fn redirect_mode(args: &[HostValue]) -> RedirectMode {
    match args.get(1).and_then(|init| init.field("redirect")) {
        Some(HostValue::String(mode)) if mode == "manual" => RedirectMode::Manual,
        Some(HostValue::String(mode)) if mode == "error" => RedirectMode::Error,
        _ => RedirectMode::Follow,
    }
}

fn build_request(args: &[HostValue]) -> Result<HttpRequest, HostValue> {
    let url = string_of(args.first().unwrap_or(&HostValue::Undefined));
    let init = args.get(1);
    let method = init
        .and_then(|i| i.field("method"))
        .filter(|m| !matches!(m, HostValue::Undefined))
        .map(string_of);
    let mut headers: Vec<(String, String)> = Vec::new();
    match init.and_then(|i| i.field("headers")) {
        Some(HostValue::Object(fields)) => {
            for (k, v) in fields {
                headers.push((k.clone(), string_of(v)));
            }
        }
        Some(HostValue::Array(pairs)) => {
            for pair in pairs {
                match pair {
                    HostValue::Array(kv) if kv.len() == 2 => {
                        headers.push((string_of(&kv[0]), string_of(&kv[1])))
                    }
                    _ => {
                        return Err(HostValue::error(
                            "TypeError",
                            "Header sequence must contain exactly two items",
                        ));
                    }
                }
            }
        }
        Some(HostValue::Headers(list)) => headers.extend(list.iter().cloned()),
        _ => {}
    }
    let body = match init.and_then(|i| i.field("body")) {
        None | Some(HostValue::Undefined) | Some(HostValue::Null) => None,
        Some(HostValue::Bytes(b) | HostValue::Buffer(b)) => Some(b.clone()),
        Some(HostValue::SearchParams(pairs)) => {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push((
                    "content-type".into(),
                    "application/x-www-form-urlencoded;charset=UTF-8".into(),
                ));
            }
            Some(
                url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(pairs.iter())
                    .finish()
                    .into_bytes(),
            )
        }
        Some(other) => {
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                headers.push(("content-type".into(), "text/plain;charset=UTF-8".into()));
            }
            Some(string_of(other).into_bytes())
        }
    };
    let method = method
        .map(|m| m.to_uppercase())
        .unwrap_or_else(|| "GET".into());
    Ok(HttpRequest {
        method,
        url,
        headers,
        body,
        timeout: Some(Duration::from_millis(TIMEOUT_MS)),
    })
}

#[cfg(test)]
mod tests;

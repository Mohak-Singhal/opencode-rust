//! `fetch` authorization for Code Mode programs, including the OpenCode API bridge and redirect checks.

use std::sync::Arc;

use futures::future::BoxFuture;
use oc_codemode::execute_tool;
use oc_codemode::host::HostValue;
use oc_schema::Metadata;
use oc_tools::ToolContext;
use oc_tools::host::PermissionError;
use serde_json::{Value, json};

use super::Stopper;

/// `codemode/fetch.ts`: the same rules as the webfetch tool, so a URL denied there is denied here. A correction
/// reaches the program as the error's message; a decline ends the execution like a declined tool call.
pub(super) fn fetch_authorize(ctx: ToolContext, stop: Stopper) -> oc_codemode::web::Authorize {
    Arc::new(move |url: String, args: Vec<HostValue>| {
        let ctx = ctx.clone();
        let stop = stop.clone();
        Box::pin(async move {
            let metadata: Metadata = execute_tool::fetch_display(&args).into_iter().collect();
            let request = ctx.permission(
                "webfetch",
                vec![url.clone()],
                Some(vec!["*".into()]),
                Some(metadata),
            );
            match ctx.host.ask_permission(request).await {
                Ok(()) => Ok(()),
                Err(PermissionError::Corrected { feedback }) => Err(HostValue::error(
                    "Error",
                    format!("The user rejected fetching {url}: {feedback}"),
                )),
                Err(PermissionError::Blocked { message })
                | Err(PermissionError::Other { message }) => {
                    Err(HostValue::error("Error", message))
                }
                Err(defect) => {
                    stop.stop(defect.into_tool_error(""));
                    Err(HostValue::error("Error", ""))
                }
            }
        }) as BoxFuture<'static, Result<(), HostValue>>
    })
}

/// `core/src/codemode/fetch.ts`: check an `opencode://` call as the equivalent `opencode api` shell command.
pub(super) fn opencode_api_authorize(
    ctx: ToolContext,
    stop: Stopper,
) -> oc_codemode::web::Authorize {
    Arc::new(move |url: String, args: Vec<HostValue>| {
        let ctx = ctx.clone();
        let stop = stop.clone();
        Box::pin(async move {
            let display = execute_tool::fetch_display(&args);
            let method = display["method"]
                .as_str()
                .unwrap_or("GET")
                .to_ascii_lowercase();
            let path = opencode_api_path(&url, &ctx.session_id).unwrap_or_else(|| "/api/".into());
            let mut metadata = Metadata::new();
            metadata.insert("method".into(), json!(method.to_ascii_uppercase()));
            metadata.insert("url".into(), json!(url.clone()));
            let request = ctx.permission(
                "shell",
                vec![format!("opencode api {method} {path}")],
                Some(vec!["opencode *".into()]),
                Some(metadata),
            );
            match ctx.host.ask_permission(request).await {
                Ok(()) => Ok(()),
                Err(PermissionError::Corrected { feedback }) => Err(HostValue::error(
                    "Error",
                    format!("The user rejected fetching {url}: {feedback}"),
                )),
                Err(PermissionError::Blocked { message } | PermissionError::Other { message }) => {
                    Err(HostValue::error("Error", message))
                }
                Err(error @ (PermissionError::Declined | PermissionError::LocationClosed)) => {
                    stop.stop(error.into_tool_error(""));
                    Err(HostValue::error("Error", ""))
                }
            }
        }) as BoxFuture<'static, Result<(), HostValue>>
    })
}

pub(super) fn opencode_api_path(raw: &str, session_id: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let mut path = url.path().to_string();
    let current = "/api/session/current";
    if path == current || path.starts_with(&format!("{current}/")) {
        path.replace_range(current.len() - "current".len()..current.len(), session_id);
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    Some(path)
}

/// Dispatches an API call through the local server adapter; the server replaces credentials and never contacts the
/// network for this request.
pub(super) fn opencode_api_fetch(ctx: ToolContext) -> oc_codemode::web::ApiFetch {
    Arc::new(move |request: oc_codemode::host::HttpRequest| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let path = opencode_api_path(&request.url, &ctx.session_id)
                .ok_or_else(|| HostValue::error("TypeError", "Invalid opencode API URL"))?;
            let internal_url = format!("http://opencode.local{path}");
            let api_request = oc_tools::host::CodeModeApiRequest {
                method: request.method.clone(),
                url: internal_url,
                directory: ctx.directory.to_string_lossy().into_owned(),
                headers: request.headers,
                body: request.body.unwrap_or_default(),
            };
            let response = ctx
                .host
                .code_mode_api(api_request)
                .await
                .map_err(|error| HostValue::error("Error", error))?;
            Ok(oc_codemode::host::HttpStreamingResponse {
                url: request.url,
                status: response.status,
                status_text: response.status_text,
                redirected: false,
                headers: response.headers,
                body: response.body,
            })
        })
            as BoxFuture<'static, Result<oc_codemode::host::HttpStreamingResponse, HostValue>>
    })
}

/// Redirects are followed by `fetch` so each new URL meets the same deny rules as the webfetch tool's hops
/// (`assertNotDenied`, which never asks), with the original call's method and the URL it redirected from.
pub(super) fn fetch_redirect_check(ctx: ToolContext) -> oc_codemode::web::CheckRedirect {
    Arc::new(move |next: String, args: Vec<HostValue>, from: String| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let mut call = args.clone();
            match call.first_mut() {
                Some(first) => *first = HostValue::String(next.clone()),
                None => call.push(HostValue::String(next.clone())),
            }
            let mut metadata: Metadata = execute_tool::fetch_display(&call).into_iter().collect();
            metadata.insert("redirectedFrom".into(), Value::String(from));
            let request = ctx.permission("webfetch", vec![next], None, Some(metadata));
            ctx.host
                .check_permission(request)
                .await
                .map_err(|error| match error {
                    PermissionError::Blocked { message } | PermissionError::Other { message } => {
                        HostValue::error("Error", message)
                    }
                    PermissionError::Corrected { feedback } => HostValue::error("Error", feedback),
                    other => HostValue::error("Error", other.into_tool_error("").model_message()),
                })
        }) as BoxFuture<'static, Result<(), HostValue>>
    })
}

//! `session.http.request` / `session.http.response` hooks around the HTTP exchange.

use std::sync::Arc;

use oc_ai::route::transport::{HttpHook, WireRequest, WireResponse};
use oc_schema::types::ModelRef;
use serde_json::{Map, Value, json};

use super::{Kind, model_json};
use crate::plugins::Plugins;

/// `session.http.request` / `session.http.response` around every HTTP request of the call
/// (`model-request.ts` `hasHttpHooks` → `options.http`). `None` when no plugin registered either.
pub fn http_hooks(
    plugins: &Arc<Plugins>,
    key: &str,
    kind: Kind,
    session_id: &str,
    agent: &str,
    model: &ModelRef,
) -> Option<Arc<dyn HttpHook>> {
    let request = plugins.has_hook(key, "session.http.request", Some(&model.provider_id));
    let response = plugins.has_hook(key, "session.http.response", Some(&model.provider_id));
    // The built-in Copilot plugin registers `http.request` for its provider, the Azure plugin for `azure`.
    let copilot = (model.provider_id == oc_ai::catalog::copilot::PROVIDER_ID
        && plugins.copilot_enabled(key))
    .then(|| crate::provider_plugins::copilot::user_agent(plugins.version()));
    let azure = plugins
        .azure_hooks(key, &model.provider_id)
        .then(|| crate::provider_plugins::copilot::user_agent(plugins.version()));
    if !request && !response && copilot.is_none() && azure.is_none() {
        return None;
    }
    let mut scope = Map::new();
    scope.insert("sessionID".into(), json!(session_id));
    scope.insert("agent".into(), json!(agent));
    scope.insert("model".into(), model_json(model));
    scope.insert("kind".into(), json!(kind.as_str()));
    Some(Arc::new(PluginHttp {
        plugins: plugins.clone(),
        key: key.to_string(),
        scope,
        request,
        response,
        copilot,
        azure,
    }))
}

struct PluginHttp {
    plugins: Arc<Plugins>,
    key: String,
    scope: Map<String, Value>,
    request: bool,
    response: bool,
    /// The Copilot hook's user agent, when the built-in hook applies.
    copilot: Option<String>,
    /// The Azure Entra hook's user agent, when the built-in hook applies.
    azure: Option<String>,
}

pub(super) fn headers_json(headers: &indexmap::IndexMap<String, String>) -> Value {
    Value::Object(headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

pub(super) fn headers_of(value: Option<&Value>) -> indexmap::IndexMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.to_ascii_lowercase(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn request_json(request: &WireRequest) -> Value {
    json!({ "url": request.url, "method": request.method, "headers": headers_json(&request.headers), "body": request.body })
}

#[async_trait::async_trait]
impl HttpHook for PluginHttp {
    async fn request(&self, mut request: WireRequest) -> Result<WireRequest, String> {
        if let Some(user_agent) = &self.copilot {
            crate::provider_plugins::copilot::http_request(&mut request, user_agent);
        }
        if let Some(user_agent) = &self.azure
            && let Some(authorization) = self.plugins.azure.bearer(&self.key, &request.url).await?
        {
            crate::provider_plugins::azure::apply(&mut request.headers, &authorization, user_agent);
        }
        if !self.request {
            return Ok(request);
        }
        let mut event = self.scope.clone();
        event.insert("request".into(), request_json(&request));
        let out = self
            .plugins
            .trigger(&self.key, "session.http.request", Value::Object(event))
            .await
            .map_err(|e| e.to_string())?;
        let Some(next) = out.get("request").and_then(Value::as_object) else {
            return Ok(request);
        };
        Ok(WireRequest {
            url: next
                .get("url")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or(request.url),
            method: next
                .get("method")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or(request.method),
            headers: headers_of(next.get("headers")),
            body: next.get("body").and_then(Value::as_str).map(String::from),
        })
    }

    async fn response(
        &self,
        request: &WireRequest,
        response: WireResponse,
    ) -> Result<WireResponse, String> {
        if !self.response {
            return Ok(response);
        }
        let mut event = self.scope.clone();
        event.insert("request".into(), request_json(request));
        event.insert(
            "response".into(),
            json!({
                "status": response.status,
                "statusText": response.status_text,
                "headers": headers_json(&response.headers),
                "body": response.body,
            }),
        );
        let out = self
            .plugins
            .trigger(&self.key, "session.http.response", Value::Object(event))
            .await
            .map_err(|e| e.to_string())?;
        let Some(next) = out.get("response").and_then(Value::as_object) else {
            return Ok(response);
        };
        Ok(WireResponse {
            status: next
                .get("status")
                .and_then(Value::as_u64)
                .map(|s| s as u16)
                .unwrap_or(response.status),
            status_text: next
                .get("statusText")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or(response.status_text),
            headers: headers_of(next.get("headers")),
            body: next.get("body").and_then(Value::as_str).map(String::from),
        })
    }

    fn wants_response(&self) -> bool {
        self.response
    }
}

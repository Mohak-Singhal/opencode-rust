//! Model resolution, `session.model.request` and `session.retry` hooks.

use std::sync::Arc;

use oc_ai::LLMRequest;
use oc_plugin::HookError;
use oc_schema::types::ModelRef;
use serde_json::{Map, Value, json};

use super::builtin::{chatgpt_retry_applies, claude_agent_applies, google_ai_plan_applies};
use super::{Kind, model_json};
use crate::plugins::Plugins;

/// The OpenAI and ChatGPT plugins' `session.model.request` hooks for the location's sign-in.
pub(super) fn openai_model_request(
    plugins: &Arc<Plugins>,
    key: &str,
    session_id: &str,
    model: &ModelRef,
    req: &mut LLMRequest,
) {
    use oc_ai::catalog::openai::{self, SignIn};
    if model.provider_id != openai::PROVIDER_ID {
        return;
    }
    let sign_in = plugins.openai.get(key);
    let chatgpt = matches!(sign_in, SignIn::TokenSharing { .. })
        && plugins.builtin_enabled(key, openai::CHATGPT_PLUGIN_ID);
    let codex = matches!(sign_in, SignIn::Codex { .. })
        && plugins.builtin_enabled(key, openai::OPENAI_PLUGIN_ID);
    if !chatgpt && !codex {
        return;
    }
    let mut http = req.http.clone().unwrap_or_default();
    let mut headers = http.headers.clone().unwrap_or_default();
    // `SessionAffinity.get(session)`: the request was assembled with it as `x-session-affinity`.
    let affinity = headers
        .get("x-session-affinity")
        .cloned()
        .unwrap_or_else(|| session_id.to_string());
    if chatgpt {
        openai::token_sharing_model_request(&mut headers, session_id, &affinity);
    }
    if codex {
        let base_url = req.model.route.endpoint.base_url.clone();
        if let Some(next) =
            openai::codex_model_request(base_url.as_deref(), &mut headers, &affinity)
            && Some(&next) != base_url.as_ref()
        {
            let mut route = (*req.model.route).clone();
            route.endpoint.base_url = Some(next);
            req.model.route = Arc::new(route);
        }
    }
    http.headers = Some(headers);
    req.http = Some(http);
}

/// `hooks.trigger("session", "experimental.model.resolve", {sessionID, agent, kind, model})`: runs whenever a
/// session resolves the model for a request. The built-in Copilot plugin's hook routes Copilot Auto; plugin hooks
/// run after it. Returns the model the request uses.
pub async fn resolve_model(
    plugins: &Arc<Plugins>,
    key: &str,
    session_id: &str,
    agent: &str,
    kind: Kind,
    model: &ModelRef,
) -> Result<ModelRef, HookError> {
    let mut model = model.clone();
    if model.provider_id == oc_ai::catalog::copilot::PROVIDER_ID && plugins.copilot_enabled(key) {
        let prompt = || last_prompt(plugins, session_id);
        if let Some(routed) = plugins
            .copilot
            .resolve(key, session_id, kind, &model, prompt)
            .await
        {
            model = routed;
        }
    }
    if !plugins.has_hook(
        key,
        "session.experimental.model.resolve",
        Some(&model.provider_id),
    ) {
        return Ok(model);
    }
    let mut reference = Map::new();
    reference.insert("providerID".into(), json!(model.provider_id));
    reference.insert("id".into(), json!(model.id));
    if let Some(variant) = &model.variant {
        reference.insert("variant".into(), json!(variant));
    }
    let event = json!({ "sessionID": session_id, "agent": agent, "kind": kind.as_str(), "model": Value::Object(reference) });
    let out = plugins
        .trigger(key, "session.experimental.model.resolve", event)
        .await?;
    Ok(out
        .get("model")
        .cloned()
        .and_then(|m| serde_json::from_value::<ModelRef>(m).ok())
        .unwrap_or(model))
}

/// The session context's last user message (`ctx.session.context`): its text and whether a file is an image.
fn last_prompt(plugins: &Arc<Plugins>, session_id: &str) -> (String, bool) {
    let entries = crate::session::history::entries(
        plugins.db(),
        session_id,
        crate::session::history::Boundary::Latest,
    )
    .unwrap_or_default();
    entries
        .iter()
        .rev()
        .find_map(|(_, message)| match message {
            oc_schema::message::Message::User { text, files, .. } => Some((
                text.clone(),
                files.iter().flatten().any(|f| f.mime.starts_with("image/")),
            )),
            _ => None,
        })
        .unwrap_or_default()
}

/// `session.model.request`: the hook may change the base URL and the headers.
pub async fn model_request(
    plugins: &Arc<Plugins>,
    key: &str,
    kind: Kind,
    session_id: &str,
    agent: &str,
    model: &ModelRef,
    req: &mut LLMRequest,
) -> Result<(), HookError> {
    if model.provider_id == oc_ai::catalog::copilot::PROVIDER_ID && plugins.copilot_enabled(key) {
        let mut http = req.http.clone().unwrap_or_default();
        let mut headers = http.headers.clone().unwrap_or_default();
        let token = plugins.copilot.session_token(key, session_id, &model.id);
        crate::provider_plugins::copilot::model_request_headers(
            &mut headers,
            kind,
            session_id,
            token,
        );
        http.headers = Some(headers);
        req.http = Some(http);
    }
    openai_model_request(plugins, key, session_id, model, req);
    if claude_agent_applies(plugins, key, &model.provider_id) {
        let fork = if kind == Kind::Primary {
            plugins
                .db()
                .session_get(session_id)
                .ok()
                .flatten()
                .and_then(|s| s.fork)
                .map(|f| f.session_id)
        } else {
            None
        };
        crate::claude_agent::hooks::model_request(kind, fork.as_deref(), req);
    }
    if !plugins.has_hook(key, "session.model.request", Some(&model.provider_id)) {
        return Ok(());
    }
    let base_url = req.model.route.endpoint.base_url.clone();
    let headers = req
        .http
        .as_ref()
        .and_then(|h| h.headers.clone())
        .unwrap_or_default();
    let mut event = json!({
        "sessionID": session_id,
        "agent": agent,
        "model": model_json(model),
        "kind": kind.as_str(),
        "headers": headers,
    });
    if let Some(url) = &base_url {
        event["baseURL"] = json!(url);
    }
    let out = plugins.trigger(key, "session.model.request", event).await?;
    let next_url = out.get("baseURL").and_then(Value::as_str).map(String::from);
    if next_url.is_some() && next_url != base_url {
        let mut route = (*req.model.route).clone();
        route.endpoint.base_url = next_url;
        req.model.route = Arc::new(route);
    }
    let headers: indexmap::IndexMap<String, String> = out
        .get("headers")
        .and_then(Value::as_object)
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let mut http = req.http.clone().unwrap_or_default();
    http.headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };
    req.http = Some(http);
    Ok(())
}

/// `session.retry`: may override the retry decision (`{retry: false}` stops retrying).
// reason: each parameter is an independent input; a parameter struct would only rename them.
#[allow(clippy::too_many_arguments)]
pub async fn retry(
    plugins: &Arc<Plugins>,
    key: &str,
    session_id: &str,
    agent: &str,
    model: &ModelRef,
    error: &oc_schema::types::SessionError,
    attempt: u32,
    decision: Value,
) -> Value {
    // The ChatGPT plugin's hook (chatgpt.ts): token-sharing failures that will not clear by
    // themselves stop retrying.
    let mut decision = decision;
    if chatgpt_retry_applies(plugins, key, &model.provider_id)
        && oc_ai::catalog::openai::token_sharing_forbids_retry(
            error.response.as_ref().map(|r| r.body.as_str()),
        )
    {
        decision = json!({ "retry": false });
    }
    // The Claude Agent plugin's hook: Claude Code already retries API failures. Replaying the whole turn here also
    // retries permanent billing errors.
    if claude_agent_applies(plugins, key, &model.provider_id) {
        decision = json!({ "retry": false });
    }
    // The Google AI plan plugin's retry hooks (google-ai-plan.ts): transient
    // 503/504s retry on Google's fixed 2s/4s delays, at most twice.
    if google_ai_plan_applies(plugins, key, &model.provider_id)
        && let Some(overridden) = oc_ai::catalog::google_ai_plan::transient_retry_decision(
            error.status,
            attempt,
            decision
                .get("retry")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )
    {
        decision = overridden;
    }
    // The Google AI plan plugin's second retry hook: on a 401, refresh the
    // access token and replay the request once.
    if google_ai_plan_applies(plugins, key, &model.provider_id)
        && error.status == Some(401)
        && attempt == 2
        && let Some(integrations) = plugins.google_ai_plan.get(key)
        && integrations
            .force_refresh_active(
                crate::provider_plugins::google_ai_plan::PROVIDER_ID,
                crate::provider_plugins::google_ai_plan::METHOD_ID,
            )
            .await
            .is_some()
    {
        decision = json!({ "retry": true, "delay": 0 });
    }
    if !plugins.has_hook(key, "session.retry", Some(&model.provider_id)) {
        return decision;
    }
    let event = json!({
        "sessionID": session_id,
        "agent": agent,
        "model": model_json(model),
        "error": error,
        "attempt": attempt,
        "decision": decision,
    });
    match plugins.trigger(key, "session.retry", event).await {
        Ok(out) => out.get("decision").cloned().unwrap_or(decision),
        Err(error) => {
            tracing::error!(%error, "session.retry hook failed");
            decision
        }
    }
}

//! Built-in plugin hooks that run alongside plugin hooks (warming, OpenAI, Claude Agent, ChatGPT retry).

use std::sync::Arc;

use oc_ai::LLMRequest;
use oc_schema::types::ModelRef;
use serde_json::json;

use super::Kind;
use crate::plugins::Plugins;

/// `WarmingPlugin`'s hook: subagent sessions are never warmed; otherwise the request (re)schedules, stops or leaves
/// the session's warming by the request model's `settings.cache` (`model.list()`'s provider settings overlaid by the
/// model's; a model the catalog doesn't list has none) and the location's top-level `warming`.
pub(super) fn warming_hook(
    plugins: &Arc<Plugins>,
    key: &str,
    kind: Kind,
    session_id: &str,
    model: &ModelRef,
    messages: &[oc_ai::types::Message],
) {
    let Ok(Some(session)) = plugins.db().session_get(session_id) else {
        return;
    };
    let cache = plugins.catalog(key).and_then(|catalog| {
        let info = catalog
            .available_models()
            .into_iter()
            .find(|m| m.provider_id == model.provider_id && m.id == model.id)?;
        let provider = catalog
            .provider(&model.provider_id)
            .and_then(|p| p.settings.as_ref());
        let settings = oc_ai::catalog::types::merge_overlay(
            oc_ai::catalog::types::model_settings(provider).as_ref(),
            oc_ai::catalog::types::model_settings(info.settings.as_ref()).as_ref(),
        )?;
        settings.get("cache")?.as_object().cloned()
    });
    let global = plugins
        .entries(key)
        .and_then(|entries| oc_config::fold::warming(&entries).cloned());
    plugins.warming.hook(crate::warming::Hook {
        key: key.to_string(),
        session_id: session_id.to_string(),
        tracked: kind != Kind::Generate,
        child: session.parent_id.is_some(),
        cache,
        global,
        model: format!("{}/{}", model.provider_id, model.id),
        text: crate::warming::last_text(messages).map(String::from),
    });
}

/// The OpenAI plugin's `session.context` / `session.compaction` hooks (openai.ts): provider `openai`
/// requests carry no output limit. The ChatGPT backend rejects one, and OpenAI counts one against
/// rate limits. Built-in plugins run before plugin hooks.
pub(super) fn omit_openai_output_limit(
    plugins: &Arc<Plugins>,
    key: &str,
    kind: Kind,
    model: &ModelRef,
    req: &mut LLMRequest,
) {
    if !matches!(kind, Kind::Primary | Kind::Compaction)
        || model.provider_id != oc_ai::catalog::openai::PROVIDER_ID
        || !plugins.builtin_enabled(key, oc_ai::catalog::openai::OPENAI_PLUGIN_ID)
    {
        return;
    }
    if let Some(generation) = req.generation.as_mut() {
        generation.max_tokens = None;
        if generation.is_empty() {
            req.generation = None;
        }
    }
}

/// The verbosity plugin's `session.context` / `session.compaction` / `session.generate` /
/// `session.title` hook (verbosity.ts): known OpenAI Responses models default to
/// `textVerbosity: "low"`.
pub(super) fn default_text_verbosity(
    plugins: &Arc<Plugins>,
    key: &str,
    model: &ModelRef,
    req: &mut LLMRequest,
) {
    if req
        .provider_options
        .as_ref()
        .is_some_and(|o| o.get("textVerbosity").is_some_and(|v| !v.is_null()))
        || !plugins.builtin_enabled(key, crate::verbosity::PLUGIN_ID)
    {
        return;
    }
    let Some(catalog) = plugins.catalog(key) else {
        return;
    };
    let Some(info) = catalog.model(&model.provider_id, &model.id) else {
        return;
    };
    if crate::verbosity::defaults_to_low(info, model.variant.as_deref()) {
        req.provider_options
            .get_or_insert_default()
            .insert("textVerbosity".into(), json!("low"));
    }
}

/// Whether the built-in Claude Agent plugin's hooks run for the provider.
pub(super) fn claude_agent_applies(plugins: &Arc<Plugins>, key: &str, provider_id: &str) -> bool {
    provider_id == crate::claude_agent::PROVIDER_ID
        && plugins.builtin_enabled(key, crate::claude_agent::PLUGIN_ID)
}

/// Whether a `session.retry` hook runs for the model: a plugin registered one, or the ChatGPT or
/// Claude Agent plugin's built-in hook applies.
pub fn has_retry_hook(plugins: &Arc<Plugins>, key: &str, provider_id: &str) -> bool {
    plugins.has_hook(key, "session.retry", Some(provider_id))
        || chatgpt_retry_applies(plugins, key, provider_id)
        || claude_agent_applies(plugins, key, provider_id)
        || google_ai_plan_applies(plugins, key, provider_id)
}

/// Whether the built-in Google AI plan plugin's hooks run for the provider.
pub(super) fn google_ai_plan_applies(plugins: &Arc<Plugins>, key: &str, provider_id: &str) -> bool {
    provider_id == oc_ai::catalog::google_ai_plan::PROVIDER_ID
        && plugins.builtin_enabled(key, "opencode.provider.google-ai-plan")
}

pub(super) fn chatgpt_retry_applies(plugins: &Arc<Plugins>, key: &str, provider_id: &str) -> bool {
    use oc_ai::catalog::openai;
    provider_id == openai::PROVIDER_ID
        && matches!(plugins.openai.get(key), openai::SignIn::TokenSharing { .. })
        && plugins.builtin_enabled(key, openai::CHATGPT_PLUGIN_ID)
}

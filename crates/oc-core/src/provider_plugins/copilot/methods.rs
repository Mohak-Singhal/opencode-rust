//! Copilot loaded-state refresh, Auto routing and session tokens
//! (extracted from `provider_plugins/copilot.rs`; behavior-neutral relocation).

use std::time::Duration;

use oc_ai::catalog::copilot::{API_VERSION, AUTO, PROVIDER_ID, State};
use oc_ai::credentials::CredentialValue;
use oc_ai::credentials::flows::copilot::normalize_domain;
use oc_schema::types::ModelRef;
use serde_json::{Value, json};

use super::account::{
    account_endpoint, decode_auto_route, fetch_models, models_key, trace_headers,
};
use super::{AUTO_MARGIN_MS, AutoRoute, Copilot, Loaded, Location};
use crate::plugin_request::Kind;

impl Copilot {
    /// `GithubCopilotPlugin.load`: the account's API endpoint (read again on every refresh, since it changes with
    /// the plan; the one stored at login is the fallback) and its model list, through the shared cache.
    pub(super) async fn load(
        &self,
        location: &Location,
        interval: Duration,
        force: bool,
    ) -> Loaded {
        let integrations = &location.integrations;
        let connection = integrations.active(PROVIDER_ID).await.ok().flatten();
        let credential = match &connection {
            Some(c) => integrations.resolve(c).await.ok().flatten(),
            None => None,
        };
        let connection_key = connection.as_ref().map(|c| c.key());
        let (
            Some(key),
            Some(CredentialValue::Oauth {
                refresh, metadata, ..
            }),
        ) = (connection_key.clone(), credential)
        else {
            return Loaded {
                connection: connection_key,
                state: State::default(),
            };
        };
        let enterprise = metadata
            .as_ref()
            .and_then(|m| m.get("enterpriseUrl"))
            .and_then(Value::as_str)
            .map(String::from);
        let endpoint = {
            let url = self.user_url(enterprise.as_deref());
            let (http, user_agent, token) =
                (self.http.clone(), self.user_agent.clone(), refresh.clone());
            self.cache
                .get(
                    &format!("github-copilot-endpoint:{key}"),
                    interval,
                    force,
                    move || {
                        account_endpoint(
                            http.clone(),
                            url.clone(),
                            token.clone(),
                            user_agent.clone(),
                        )
                    },
                )
                .await
                .ok()
                .flatten()
        };
        let url = endpoint.filter(|e| !e.is_empty()).unwrap_or_else(|| {
            oc_ai::credentials::flows::copilot::copilot_base_url(metadata.as_ref())
        });
        let headers = location.headers.read().clone().unwrap_or_default();
        let models = {
            let models_key = models_key(&key, &url, &headers);
            let (http, user_agent, token, base) = (
                self.http.clone(),
                self.user_agent.clone(),
                refresh.clone(),
                url.clone(),
            );
            self.cache
                .get(&models_key, interval, force, move || {
                    fetch_models(
                        http.clone(),
                        base.clone(),
                        headers.clone(),
                        token.clone(),
                        user_agent.clone(),
                    )
                })
                .await
                .ok()
        };
        Loaded {
            connection: Some(key.clone()),
            state: State {
                base_url: Some(url),
                token: Some(refresh),
                models,
                connection: Some(key),
            },
        }
    }

    /// Test-only: the API base that replaces `https://api.github.com` for the account lookup.
    pub fn set_github_api(&self, base: Option<String>) {
        *self.github_api.write() = base;
    }

    /// `userURL(enterprise)`.
    fn user_url(&self, enterprise: Option<&str>) -> String {
        let api = match (self.github_api.read().clone(), enterprise) {
            (Some(api), _) => api.trim_end_matches('/').to_string(),
            (None, Some(enterprise)) => format!("https://api.{}", normalize_domain(enterprise)),
            (None, None) => "https://api.github.com".to_string(),
        };
        format!("{api}/copilot_internal/user")
    }

    /// The `experimental.model.resolve` hook: a session on Copilot's `auto` model is served by the model Copilot's
    /// router picked for it. Titles use Copilot's utility model, so they never route. `prompt` gives the session's
    /// last user message text and whether it carries an image. `None` leaves the model as it is.
    pub async fn resolve(
        &self,
        key: &str,
        session_id: &str,
        kind: Kind,
        model: &ModelRef,
        prompt: impl FnOnce() -> (String, bool),
    ) -> Option<ModelRef> {
        if model.provider_id != PROVIDER_ID || model.id != AUTO || kind == Kind::Title {
            return None;
        }
        let location = self.locations.lock().get(key).cloned()?;
        let now = oc_schema::id::now_ms() as i64;
        let state = location.state.read().clone();
        let cached = location.routes.lock().get(session_id).cloned();
        let current = match cached {
            Some(route) if route.until > now && Some(&route.account) == state.token.as_ref() => {
                Some(route)
            }
            _ => self.route(&location, &state, prompt).await,
        }?;
        let now = oc_schema::id::now_ms() as i64;
        let mut routes = location.routes.lock();
        routes.retain(|_, route| route.until > now);
        routes.insert(session_id.to_string(), current.clone());
        Some(ModelRef {
            id: current.model,
            provider_id: PROVIDER_ID.into(),
            variant: None,
        })
    }

    /// `route`: asks Copilot's router (`POST <base>/auto`, 5 s) for the session's model. Without an answer for a
    /// listed model, the account's chat fallback (or the first Auto pool model), routed again in 5 minutes.
    async fn route(
        &self,
        location: &Location,
        state: &State,
        prompt: impl FnOnce() -> (String, bool),
    ) -> Option<AutoRoute> {
        let (Some(base_url), Some(token), Some(models)) =
            (&state.base_url, &state.token, &state.models)
        else {
            return None;
        };
        let (text, image) = prompt();
        let mut body = serde_json::Map::new();
        body.insert("prompt".into(), json!(text));
        if image {
            body.insert("has_image".into(), json!(true));
        }
        let mut headers = location.headers.read().clone().unwrap_or_default();
        headers.insert("Authorization".into(), format!("Bearer {token}"));
        headers.insert("User-Agent".into(), self.user_agent.clone());
        headers.insert("X-GitHub-Api-Version".into(), API_VERSION.into());
        let mut request = self
            .http
            .post(format!("{base_url}/auto"))
            .header("content-type", "application/json");
        for (name, value) in &headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let request = request
            .headers(trace_headers())
            .body(Value::Object(body).to_string());
        let exchange = async {
            let response = request.send().await.map_err(|e| e.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "StatusCode: non 2xx status code ({})",
                    response.status().as_u16()
                ));
            }
            let value: Value = response.json().await.map_err(|e| e.to_string())?;
            decode_auto_route(&value).ok_or_else(|| {
                "Expected { session_token, expires_at, selected_model: { id } }".to_string()
            })
        };
        let picked = match tokio::time::timeout(Duration::from_secs(5), exchange).await {
            Ok(Ok(picked)) => Some(picked),
            Ok(Err(cause)) => {
                tracing::warn!(%cause, "Copilot Auto routing failed");
                None
            }
            Err(_) => {
                tracing::warn!(cause = "TimeoutError", "Copilot Auto routing failed");
                None
            }
        };
        let now = oc_schema::id::now_ms() as i64;
        if let Some((session_token, expires_at, selected)) = picked
            && models.contains_key(&selected)
        {
            // Route again before the token can expire mid-request.
            return Some(AutoRoute {
                model: selected,
                account: token.clone(),
                token: Some(session_token),
                until: (expires_at * 1000.0) as i64 - AUTO_MARGIN_MS,
            });
        }
        // Retry routing soon when the router fails or picks a model this client cannot serve.
        let fallback = models
            .values()
            .find(|m| m.is_chat_fallback == Some(true))
            .or_else(|| {
                models
                    .values()
                    .find(|m| m.auto_discount.is_some_and(|d| d != 0.0 && !d.is_nan()))
            })?;
        Some(AutoRoute {
            model: fallback.id.clone(),
            account: token.clone(),
            token: None,
            until: now + AUTO_MARGIN_MS,
        })
    }

    /// The Auto pick's session token for a request on `model_id`: Copilot rejects it for any other model.
    pub fn session_token(&self, key: &str, session_id: &str, model_id: &str) -> Option<String> {
        let location = self.locations.lock().get(key).cloned()?;
        let routes = location.routes.lock();
        routes
            .get(session_id)
            .filter(|route| route.model == model_id)
            .and_then(|route| route.token.clone())
    }

    /// The `compaction` hook: compaction rewrites the prompt, so the request after it routes again, like Copilot's
    /// own clients. The compaction request itself still carries the current pick's token.
    pub fn compacted(&self, key: &str, session_id: &str) {
        let Some(location) = self.locations.lock().get(key).cloned() else {
            return;
        };
        if let Some(route) = location.routes.lock().get_mut(session_id) {
            route.until = 0;
        }
    }
}

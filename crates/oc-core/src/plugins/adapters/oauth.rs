//! Plugin-supplied OAuth methods.

use super::super::Plugins;
use async_trait::async_trait;
use oc_plugin::LocationRef;
use serde_json::Value;
use std::sync::{Arc, Weak};

/// A plugin OAuth method: `authorize(answer)` runs in the sidecar inside a per-attempt scope; the
/// returned callback handle finishes the attempt.
pub(in super::super) struct PluginOAuth {
    pub(in super::super) plugins: Weak<Plugins>,
    pub(in super::super) key: String,
    pub(in super::super) integration_id: String,
    pub(in super::super) info: oc_ai::credentials::integration::OAuthMethodInfo,
    pub(in super::super) authorize: String,
    pub(in super::super) refresh: Option<String>,
    /// The plugin API's `revoke` (2.4.1): signs the credential out remotely before it is removed.
    pub(in super::super) revoke: Option<String>,
}

pub(super) fn flow_error(e: oc_plugin::CallError) -> oc_ai::credentials::integration::FlowError {
    oc_ai::credentials::integration::FlowError::new(match e {
        oc_plugin::CallError::Remote(e) => e.message,
        other => other.to_string(),
    })
}

fn oauth_value(
    v: Value,
) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::OAuthValue> {
    match serde_json::from_value::<oc_ai::credentials::CredentialValue>(v) {
        Ok(oc_ai::credentials::CredentialValue::Oauth {
            method_id,
            refresh,
            access,
            expires,
            metadata,
        }) => Ok(oc_ai::credentials::OAuthValue {
            method_id,
            refresh,
            access,
            expires,
            metadata,
        }),
        _ => Err(oc_ai::credentials::integration::FlowError::new(
            "Invalid OAuth credential from plugin",
        )),
    }
}

#[async_trait]
impl oc_ai::credentials::OAuthMethod for PluginOAuth {
    fn integration_id(&self) -> String {
        self.integration_id.clone()
    }

    fn info(&self) -> oc_ai::credentials::integration::OAuthMethodInfo {
        self.info.clone()
    }

    async fn authorize(
        &self,
        answer: oc_ai::credentials::form::FormAnswer,
        scope: tokio_util::sync::CancellationToken,
    ) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::AuthorizeResult> {
        use oc_ai::credentials::integration::FlowError;
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let location = LocationRef::new(self.key.clone());
        let attempt = format!("oauth-{}", oc_schema::id::ascending("att"));
        let out = host
            .invoke(
                &location,
                &self.authorize,
                vec![Value::Object(answer)],
                Some(&attempt),
            )
            .await
            .map_err(flow_error)?;
        // The attempt's resources (loopback servers) close with its scope.
        {
            let (host, location, attempt, scope) = (
                host.clone(),
                location.clone(),
                attempt.clone(),
                scope.clone(),
            );
            tokio::spawn(async move {
                scope.cancelled().await;
                host.close_scope(&location, &attempt).await;
            });
        }
        let callback = out
            .get("callback")
            .and_then(oc_plugin::protocol::function_handle)
            .map(String::from)
            .ok_or_else(|| FlowError::new("OAuth authorization has no callback"))?;
        let url = out
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let instructions = out
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let expires_at = out.get("expiresAt").and_then(Value::as_u64);
        // An `auto` authorization may accept the redirect URL a user pasted (`submit`, #63315); a rejected paste keeps
        // its own error and the attempt waiting.
        let submit = match out
            .get("submit")
            .and_then(oc_plugin::protocol::function_handle)
        {
            Some(handle) if out.get("mode").and_then(Value::as_str) != Some("code") => {
                let (host, location, attempt, handle) = (
                    host.clone(),
                    location.clone(),
                    attempt.clone(),
                    handle.to_string(),
                );
                let submit: oc_ai::credentials::integration::SubmitFn =
                    Arc::new(move |pasted: String| {
                        let (host, location, attempt, handle) = (
                            host.clone(),
                            location.clone(),
                            attempt.clone(),
                            handle.clone(),
                        );
                        Box::pin(async move {
                            host.invoke(
                                &location,
                                &handle,
                                vec![Value::String(pasted)],
                                Some(&attempt),
                            )
                            .await
                            .map(|_| ())
                            .map_err(|e| flow_error(e).message)
                        })
                    });
                Some(submit)
            }
            _ => None,
        };
        let callback = if out.get("mode").and_then(Value::as_str) == Some("code") {
            oc_ai::credentials::OAuthCallback::Code(Box::new(move |code: String| {
                Box::pin(async move {
                    oauth_value(
                        host.invoke(
                            &location,
                            &callback,
                            vec![Value::String(code)],
                            Some(&attempt),
                        )
                        .await
                        .map_err(flow_error)?,
                    )
                })
            }))
        } else {
            oc_ai::credentials::OAuthCallback::Auto(Box::pin(async move {
                oauth_value(
                    host.invoke(&location, &callback, vec![], Some(&attempt))
                        .await
                        .map_err(flow_error)?,
                )
            }))
        };
        Ok(oc_ai::credentials::AuthorizeResult {
            url,
            instructions,
            expires_at,
            callback,
            submit,
        })
    }

    fn can_refresh(&self) -> bool {
        self.refresh.is_some()
    }

    async fn refresh(
        &self,
        value: oc_ai::credentials::OAuthValue,
    ) -> oc_ai::credentials::integration::FlowResult<oc_ai::credentials::OAuthValue> {
        use oc_ai::credentials::integration::FlowError;
        let Some(handle) = &self.refresh else {
            return Ok(value);
        };
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let input = serde_json::to_value(value.into_value()).unwrap_or_default();
        oauth_value(
            host.invoke(
                &LocationRef::new(self.key.clone()),
                handle,
                vec![input],
                None,
            )
            .await
            .map_err(flow_error)?,
        )
    }

    fn can_revoke(&self) -> bool {
        self.revoke.is_some()
    }

    async fn revoke(
        &self,
        value: oc_ai::credentials::OAuthValue,
    ) -> oc_ai::credentials::integration::FlowResult<()> {
        use oc_ai::credentials::integration::FlowError;
        let Some(handle) = &self.revoke else {
            return Ok(());
        };
        let plugins = self
            .plugins
            .upgrade()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?;
        let host = plugins
            .host
            .get()
            .ok_or_else(|| FlowError::new("Plugin host is not running"))?
            .clone();
        let input = serde_json::to_value(value.into_value()).unwrap_or_default();
        host.invoke(
            &LocationRef::new(self.key.clone()),
            handle,
            vec![input],
            None,
        )
        .await
        .map(|_| ())
        .map_err(flow_error)
    }
}

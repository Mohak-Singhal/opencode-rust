//! `packages/core/src/voice.ts`: which voice models a location may start, and the session it starts for one of them.
//!
//! A model comes from models.dev, so nothing here invents a list: an engine whose provider has a connection offers the
//! realtime models the catalog returns for it, and one without a connection offers the same models marked unavailable.
//! Starting a session needs a key, the same `Integration` connections every other provider resolves credentials from.

use oc_ai::catalog::{Catalog, ModelInfo};
use oc_ai::credentials::{ConnectionInfo, CredentialValue, IntegrationError, Integrations};
use oc_ai::realtime::{self, ConnectInput, Engine, Transport, TransportInput, TransportType};

/// The provider OpenCode hosts GPT-Live on, billed to the workspace whose credential starts a session.
const OPENCODE_LIVE_PROVIDER: &str = "opencode";

const MISSING_LIVE_KEY: &str = "GPT-Live needs an OpenAI API key (a stored key or OPENAI_API_KEY) or an OpenCode Console connection on the server. ChatGPT sign-in can't start voice sessions.";
const MISSING_OPENAI_KEY: &str = "Voice needs an OpenAI API key on the server (a stored key or OPENAI_API_KEY). ChatGPT sign-in can't start voice sessions.";
const MISSING_XAI_KEY: &str =
    "Voice needs an xAI API key on the server (a stored key or XAI_API_KEY).";
const MISSING_GOOGLE_KEY: &str = "Voice needs a Google API key on the server (a stored key, GEMINI_API_KEY, GOOGLE_GENERATIVE_AI_API_KEY, or GOOGLE_API_KEY).";

/// One model a caller may name in a session request.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceModel {
    pub model: String,
    pub name: String,
    pub engine: String,
    pub provider: String,
    pub transports: Vec<TransportType>,
    pub available: bool,
}

impl VoiceModel {
    fn of(engine: Engine, provider: &str, model: &str, name: &str, available: bool) -> Self {
        Self {
            model: model.into(),
            name: name.into(),
            engine: engine.id.into(),
            provider: provider.into(),
            transports: engine.transports.to_vec(),
            available,
        }
    }
}

/// A model offered for a session, with what starts it.
struct Offer {
    engine: Engine,
    provider: String,
    /// The catalog model behind the offer, absent when the provider has no connection.
    model: Option<ModelInfo>,
    info: VoiceModel,
    connection: Option<ConnectionInfo>,
}

pub struct Models {
    pub models: Vec<VoiceModel>,
    pub default: Option<String>,
}

/// Why a session cannot start: the model is not offered, or no credential would start it.
#[derive(Debug, Clone)]
pub enum VoiceError {
    InvalidRequest(String),
    Unavailable {
        message: String,
        service: Option<String>,
    },
}

/// The active connection: stored credentials (selected first, then newest) beat env connections, as
/// `Integrations::active` resolves them. Upstream looks for the same thing here.
async fn find_connection(integrations: &Integrations, provider: &str) -> Option<ConnectionInfo> {
    integrations.active(provider).await.ok().flatten()
}

/// Where an engine's sessions start: its provider with the server's key or, for GPT-Live without an OpenAI key,
/// OpenCode's hosted GPT-Live with the server's OpenCode Console connection.
async fn source(integrations: &Integrations, engine: Engine) -> Option<(String, ConnectionInfo)> {
    if let Some(connection) = find_connection(integrations, engine.provider).await {
        return Some((engine.provider.into(), connection));
    }
    if engine.id != "openai-live" {
        return None;
    }
    let connection = find_connection(integrations, OPENCODE_LIVE_PROVIDER).await;
    connection.map(|connection| (OPENCODE_LIVE_PROVIDER.into(), connection))
}

/// Each engine's voice models from the provider that would start them, newest first. models.dev's `realtime` entries
/// are the models an engine speaks; a provider with a connection offers the enabled ones at their own URLs, and one
/// without lists them all, unavailable.
async fn offered(catalog: &Catalog, integrations: &Integrations) -> Vec<Offer> {
    let available = catalog.available_models_of(&["realtime".to_string()]);
    let mut out: Vec<Offer> = Vec::new();
    for engine in realtime::ENGINES {
        let found = source(integrations, *engine).await;
        let provider = found
            .as_ref()
            .map(|(provider, _)| provider.clone())
            .unwrap_or_else(|| engine.provider.into());
        let voices = catalog.voice_entries(&provider, engine.api);

        if let Some((_, connection)) = found {
            // With a usable connection, only offer models the location's effective catalog enables.
            for voice in &voices {
                let Some(model) = available
                    .iter()
                    .find(|model| model.provider_id == provider && model.model_id == voice.id)
                else {
                    continue;
                };
                if out.iter().any(|offer| offer.info.model == model.id) {
                    continue;
                }
                out.push(Offer {
                    engine: *engine,
                    provider: provider.clone(),
                    model: Some((*model).clone()),
                    info: VoiceModel::of(*engine, &provider, &model.id, &model.name, true),
                    connection: Some(connection.clone()),
                });
            }
        } else {
            // Without credentials, upstream still lists models.dev voice models as unavailable.
            for voice in voices {
                if out.iter().any(|offer| offer.info.model == voice.id) {
                    continue;
                }
                out.push(Offer {
                    engine: *engine,
                    provider: provider.clone(),
                    model: None,
                    info: VoiceModel::of(*engine, &provider, &voice.id, &voice.name, false),
                    connection: None,
                });
            }
        }
    }
    out
}

pub async fn models(catalog: &Catalog, integrations: &Integrations) -> Models {
    let list = offered(catalog, integrations).await;
    let models: Vec<VoiceModel> = list.into_iter().map(|offer| offer.info).collect();
    let default = models
        .iter()
        .find(|model| model.available)
        .map(|model| model.model.clone());
    Models { models, default }
}

/// What a credential starts a session with: a provider's API key on its own API, or an OpenCode Console API key or
/// account sign-in on OpenCode's hosted GPT-Live, at the model's URL, for the workspace the sign-in chose.
struct Access {
    api_key: String,
    base_url: Option<String>,
    headers: Option<serde_json::Map<String, serde_json::Value>>,
}

fn session_access(
    provider: &str,
    credential: CredentialValue,
    model: Option<&ModelInfo>,
) -> Option<Access> {
    if provider != OPENCODE_LIVE_PROVIDER {
        return match credential {
            CredentialValue::Key { key, .. } => Some(Access {
                api_key: key,
                base_url: None,
                headers: None,
            }),
            _ => None,
        };
    }
    let base_url = model
        .and_then(|model| model.settings.as_ref())
        .and_then(|settings| settings.get("baseURL"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)?;
    match credential {
        CredentialValue::External { .. } => None,
        CredentialValue::Oauth {
            access, metadata, ..
        } => {
            let headers = metadata.and_then(|metadata| {
                metadata
                    .get("orgID")
                    .and_then(|org| org.as_str())
                    .map(|org| {
                        let mut headers = serde_json::Map::new();
                        headers.insert("x-opencode-org-id".into(), org.into());
                        headers
                    })
            });
            Some(Access {
                api_key: access,
                base_url: Some(base_url),
                headers,
            })
        }
        CredentialValue::Key { key, metadata } => {
            let headers = metadata.and_then(|metadata| {
                metadata
                    .get("orgID")
                    .and_then(|org| org.as_str())
                    .map(|org| {
                        let mut headers = serde_json::Map::new();
                        headers.insert("x-opencode-org-id".into(), org.into());
                        headers
                    })
            });
            Some(Access {
                api_key: key,
                base_url: Some(base_url),
                headers,
            })
        }
    }
}

fn missing_key(engine: Engine) -> String {
    if engine.id == "openai-live" {
        return MISSING_LIVE_KEY.into();
    }
    match engine.provider {
        "openai" => MISSING_OPENAI_KEY.into(),
        "xai" => MISSING_XAI_KEY.into(),
        _ => MISSING_GOOGLE_KEY.into(),
    }
}

/// Starts a session for `model`, the caller's own settings and transport.
pub async fn session(
    http: &reqwest::Client,
    catalog: &Catalog,
    integrations: &Integrations,
    model: &str,
    settings: Option<serde_json::Map<String, serde_json::Value>>,
    transport: TransportInput,
) -> Result<Transport, VoiceError> {
    let list = offered(catalog, integrations).await;
    let Some(offer) = list.iter().find(|offer| offer.info.model == model) else {
        let listed = list
            .iter()
            .map(|offer| offer.info.model.clone())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(VoiceError::InvalidRequest(format!(
            "Unsupported voice model: {model}. This server lists {}.",
            if listed.is_empty() {
                "none".into()
            } else {
                listed
            }
        )));
    };
    let credential = match &offer.connection {
        Some(connection) => {
            integrations
                .resolve(connection)
                .await
                .map_err(|error: IntegrationError| VoiceError::Unavailable {
                    message: error.to_string(),
                    service: Some(offer.provider.clone()),
                })?
        }
        None => None,
    };
    let access = credential
        .and_then(|credential| session_access(&offer.provider, credential, offer.model.as_ref()));
    let Some(access) = access else {
        return Err(VoiceError::Unavailable {
            message: missing_key(offer.engine),
            service: Some(offer.engine.provider.into()),
        });
    };
    let model = offer
        .model
        .as_ref()
        .map(|model| model.model_id.clone())
        .unwrap_or_else(|| model.to_string());
    realtime::connect(
        http,
        &ConnectInput {
            engine: offer.engine,
            model,
            api_key: access.api_key,
            base_url: access.base_url,
            headers: access.headers,
            session: settings,
            transport,
        },
    )
    .await
    .map_err(|error| match error.tag() {
        "InvalidRequest" | "UnsupportedOperation" => VoiceError::InvalidRequest(error.to_string()),
        _ => VoiceError::Unavailable {
            message: error.to_string(),
            service: Some(offer.provider.clone()),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_ai::catalog::{
        Access, Catalog, CatalogPlugin, ModelInfo, ProviderEditor, ProviderInfo, VoiceEntry,
    };
    use oc_ai::credentials::{EnvSource, Integrations, MemoryCredentialStore, Method};
    use std::sync::Arc;

    /// Providers whose models a test controls, the way models.dev registers voice models.
    struct Providers(Vec<(ProviderInfo, Vec<ModelInfo>, Vec<VoiceEntry>)>);

    impl CatalogPlugin for Providers {
        fn providers(&mut self, editor: &mut ProviderEditor) {
            for (info, models, voices) in &self.0 {
                editor.add(info.clone(), models.clone(), None);
                editor.set_voices(&info.id, voices.clone());
            }
        }
    }

    /// The voice API a fixture provider's single voice model speaks, per engine.
    fn voice_api(id: &str) -> &'static str {
        match id {
            "xai" => "realtime",
            "google" => "bidi-generate-content",
            _ => "live",
        }
    }

    /// A catalog with one realtime model per provider plus any chat model, all enabled.
    fn catalog(providers: &[(&str, &str, Option<&str>)]) -> Catalog {
        let mut list = Providers(vec![]);
        for (id, voice, key_env) in providers {
            let mut info = ProviderInfo::empty(id);
            info.integration_id = if key_env.is_some() {
                Some((*id).into())
            } else {
                None
            };
            let mut voice_model = ModelInfo::default_for(id, voice);
            voice_model.kind = Some("realtime".into());
            voice_model.name = format!("{id} voice");
            let mut models = vec![voice_model];
            if *id == "openai" {
                let mut chat = ModelInfo::default_for(id, "gpt-4.1");
                chat.kind = Some("chat".into());
                models.push(chat);
            }
            let voices = vec![VoiceEntry {
                id: (*voice).into(),
                name: format!("{id} voice"),
                api: voice_api(id).into(),
                release_date: "2026-01-01".into(),
            }];
            list.0.push((info, models, voices));
        }
        let mut plugins: Vec<Box<dyn CatalogPlugin + '_>> = vec![Box::new(list)];
        let mut access = Access::new();
        for (id, _, key_env) in providers {
            if key_env.is_some() {
                access = access.integration(*id, vec!["env".into()]);
            }
        }
        Catalog::build(&mut plugins, &access)
    }

    fn integrations(env: Option<&str>) -> Arc<Integrations> {
        let value = env.map(str::to_string);
        let env: EnvSource = Arc::new(move |_| value.clone());
        let integrations = Integrations::with(MemoryCredentialStore::shared(), env, Arc::new(|| 0));
        for id in ["openai", "xai", "google", "opencode"] {
            integrations.register_method(
                id,
                Method::Env {
                    names: vec![format!("{}_API_KEY", id.to_uppercase())],
                },
            );
            integrations.register_method(
                id,
                Method::Key {
                    label: None,
                    form: None,
                },
            );
        }
        integrations
    }

    #[tokio::test]
    async fn only_realtime_models_are_voice_models_and_only_chat_models_are_not() {
        let catalog = catalog(&[("openai", "gpt-realtime", None)]);
        let list = models(&catalog, &integrations(None)).await;
        assert_eq!(list.models.len(), 1, "a chat model is not a voice model");
        assert_eq!(list.models[0].model, "gpt-realtime");
        // models.dev says which API the model speaks; the fixture voice speaks `live`, GPT-Live's API.
        assert_eq!(list.models[0].engine, "openai-live");
        assert_eq!(list.models[0].provider, "openai");
        // Without a key nothing starts a session, so there is no default.
        assert!(!list.models[0].available);
        assert_eq!(list.default, None);
    }

    #[tokio::test]
    async fn a_provider_with_a_key_offers_its_model_and_becomes_the_default() {
        let catalog = catalog(&[("openai", "gpt-realtime", Some("OPENAI_API_KEY"))]);
        let list = models(&catalog, &integrations(Some("sk-test"))).await;
        assert_eq!(list.models[0].available, true);
        assert_eq!(list.default.as_deref(), Some("gpt-realtime"));
    }

    #[tokio::test]
    async fn an_unsupported_model_lists_what_this_server_offers() {
        let catalog = catalog(&[("openai", "gpt-realtime", None)]);
        let error = session(
            &reqwest::Client::new(),
            &catalog,
            &integrations(None),
            "nope",
            None,
            oc_ai::realtime::TransportInput::Websocket,
        )
        .await
        .unwrap_err();
        let VoiceError::InvalidRequest(message) = error else {
            panic!("an unknown model is the caller's mistake");
        };
        assert_eq!(
            message,
            "Unsupported voice model: nope. This server lists gpt-realtime."
        );
    }

    #[tokio::test]
    async fn a_known_model_without_a_key_says_which_key_it_needs() {
        let catalog = catalog(&[("openai", "gpt-realtime", None)]);
        let error = session(
            &reqwest::Client::new(),
            &catalog,
            &integrations(None),
            "gpt-realtime",
            None,
            oc_ai::realtime::TransportInput::Websocket,
        )
        .await
        .unwrap_err();
        let VoiceError::Unavailable { message, service } = error else {
            panic!("a missing key is a service problem, not a bad request");
        };
        assert_eq!(service.as_deref(), Some("openai"));
        assert!(message.contains("OpenAI API key"), "{message}");
        assert!(
            message.contains("ChatGPT sign-in can't start voice sessions"),
            "{message}"
        );
    }

    /// A catalog whose openai provider speaks two voice APIs, newest voice first in neither list order.
    fn two_api_catalog(key_env: Option<&str>) -> Catalog {
        let mut info = ProviderInfo::empty("openai");
        info.integration_id = key_env.map(|_| "openai".into());
        let realtime_model = |id: &str| {
            let mut model = ModelInfo::default_for("openai", id);
            model.kind = Some("realtime".into());
            model.name = format!("{id} name");
            model
        };
        let models = vec![
            realtime_model("gpt-live-x"),
            realtime_model("gpt-realtime-x"),
        ];
        let voices = vec![
            VoiceEntry {
                id: "gpt-realtime-x".into(),
                name: "gpt-realtime-x name".into(),
                api: "realtime".into(),
                release_date: "2026-02-01".into(),
            },
            VoiceEntry {
                id: "gpt-live-x".into(),
                name: "gpt-live-x name".into(),
                api: "live".into(),
                release_date: "2026-01-01".into(),
            },
        ];
        let mut plugins: Vec<Box<dyn CatalogPlugin + '_>> =
            vec![Box::new(Providers(vec![(info, models, voices)]))];
        let mut access = Access::new();
        if key_env.is_some() {
            access = access.integration("openai", vec!["env".into()]);
        }
        Catalog::build(&mut plugins, &access)
    }

    #[tokio::test]
    async fn without_a_connection_each_engine_lists_its_own_api_unavailable() {
        let catalog = two_api_catalog(None);
        let list = models(&catalog, &integrations(None)).await;
        let offered: Vec<(&str, &str, bool)> = list
            .models
            .iter()
            .map(|model| (model.model.as_str(), model.engine.as_str(), model.available))
            .collect();
        assert_eq!(
            offered,
            [
                ("gpt-live-x", "openai-live", false),
                ("gpt-realtime-x", "openai-realtime", false),
            ],
            "models.dev says which API each model speaks, so each engine lists only its own"
        );
        assert_eq!(list.default, None);
    }

    #[tokio::test]
    async fn with_a_connection_only_models_the_catalog_voices_name_are_offered() {
        let catalog = two_api_catalog(Some("OPENAI_API_KEY"));
        let list = models(&catalog, &integrations(Some("sk-test"))).await;
        let offered: Vec<(&str, &str, bool)> = list
            .models
            .iter()
            .map(|model| (model.model.as_str(), model.engine.as_str(), model.available))
            .collect();
        assert_eq!(
            offered,
            [
                ("gpt-live-x", "openai-live", true),
                ("gpt-realtime-x", "openai-realtime", true),
            ]
        );
        assert_eq!(list.default.as_deref(), Some("gpt-live-x"));
    }
}

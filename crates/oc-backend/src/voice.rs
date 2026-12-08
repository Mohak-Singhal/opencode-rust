//! `packages/server/src/handlers/voice.ts`: the two voice operations over `oc_core::voice`.

use oc_ai::realtime::TransportInput;
use oc_server::generated as api;
use oc_server::{ApiError, Backend, RequestContext};

/// The voice models this location may start.
pub async fn models(
    engine: &crate::engine::Engine,
    ctx: &RequestContext,
) -> Result<api::VoiceModelsResponse, ApiError> {
    let loc = engine.locations.get(&ctx.location.directory).await?;
    let catalog = engine.catalog(&loc).await?;
    let list = oc_core::voice::models(&catalog, &engine.models().integrations).await;
    Ok(api::VoiceModelsResponse {
        data: api::VoiceModelsResponseData {
            models: list.models.into_iter().map(model).collect(),
            default: list.default,
        },
    })
}

fn model(model: oc_core::voice::VoiceModel) -> api::VoiceModel {
    api::VoiceModel {
        model: model.model,
        name: model.name,
        engine: model.engine,
        provider: model.provider,
        transports: model.transports.into_iter().map(transport_type).collect(),
        available: model.available,
    }
}

fn transport_type(kind: oc_ai::realtime::TransportType) -> api::VoiceTransportType {
    match kind {
        oc_ai::realtime::TransportType::Webrtc => api::VoiceTransportType::Webrtc,
        oc_ai::realtime::TransportType::Websocket => api::VoiceTransportType::Websocket,
    }
}

/// Starts a session: upstream answers `InvalidRequestError` for a model it does not list and `ServiceUnavailableError`
/// for a provider no credential would start.
pub async fn session(
    engine: &crate::engine::Engine,
    ctx: &RequestContext,
    body: api::ExperimentalVoiceSessionBody,
) -> Result<api::VoiceSessionResponse, ApiError> {
    let loc = engine.locations.get(&ctx.location.directory).await?;
    let catalog = engine.catalog(&loc).await?;
    let transport = transport(body.transport);
    let http = oc_util::http::client();
    let result = oc_core::voice::session(
        &http,
        &catalog,
        &engine.models().integrations,
        &body.model,
        body.session,
        transport,
    )
    .await;
    let transport = result.map_err(|error| match error {
        oc_core::voice::VoiceError::InvalidRequest(message) => ApiError::invalid_request(message),
        oc_core::voice::VoiceError::Unavailable { message, service } => {
            ApiError::service_unavailable(message, service)
        }
    })?;
    Ok(api::VoiceSessionResponse {
        data: api::VoiceSessionResponseData {
            transport: match transport {
                oc_ai::realtime::Transport::Webrtc { sdp } => {
                    api::VoiceTransport::VoiceWebRTCTransport(api::VoiceWebRTCTransport {
                        r#type: Default::default(),
                        sdp,
                    })
                }
                oc_ai::realtime::Transport::Websocket {
                    url,
                    token,
                    expires_at,
                } => api::VoiceTransport::VoiceWebSocketTransport(api::VoiceWebSocketTransport {
                    r#type: Default::default(),
                    url,
                    token,
                    expires_at: api::JsNumber(expires_at),
                }),
            },
        },
    })
}

fn transport(input: api::VoiceTransportInput) -> TransportInput {
    match input {
        api::VoiceTransportInput::VoiceWebRTCTransportInput(webrtc) => TransportInput::Webrtc {
            sdp: webrtc.sdp,
            dcid: webrtc.dcid.map(|number| number.0),
        },
        api::VoiceTransportInput::VoiceWebSocketTransportInput(_) => TransportInput::Websocket,
    }
}

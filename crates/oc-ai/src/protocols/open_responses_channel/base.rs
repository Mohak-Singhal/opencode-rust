//! Protocol checks of a single Open Responses WebSocket exchange.

use super::event::{decode_channel_event, event_error, event_type, response_id};
use crate::error::AIError;
use crate::protocols::open_responses::provider_failure_with_body;
use crate::route::websocket::{
    ChannelCheckpoint, ChannelCreate, ChannelDriver, ChannelMode, ChannelObservation,
};
use serde_json::Value;

/// The protocol checks of one exchange (`driver` in open-responses-channel.ts).
pub struct BaseDriver {
    id: String,
    name: String,
    message: String,
    response_id: Option<String>,
    terminal: bool,
}

impl BaseDriver {
    pub fn new(id: &str, name: &str, message: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            message: message.into(),
            response_id: None,
            terminal: false,
        }
    }

    fn observe_event(&mut self, event: &Value, frame: &str) -> Result<ChannelObservation, AIError> {
        let (id, name) = (self.id.as_str(), self.name.as_str());
        let kind = event_type(event);
        if self.terminal {
            return Err(event_error(
                id,
                format!("{name} emitted {kind} after a terminal event"),
                frame,
            ));
        }
        if kind == "error" {
            self.terminal = true;
            return Ok(ChannelObservation::ProviderFailure(
                provider_failure_with_body(event, &format!("{name} stream error"), frame),
            ));
        }
        if kind == "response.failed" {
            self.terminal = true;
            if let (Some(current), Some(id2)) = (
                &self.response_id,
                response_id(event).filter(|s| !s.is_empty()),
            ) && current != id2
            {
                return Err(event_error(
                    id,
                    format!("{name} response ID changed during execution"),
                    frame,
                ));
            }
            return Ok(ChannelObservation::ProviderFailure(
                provider_failure_with_body(event, &format!("{name} response failed"), frame),
            ));
        }
        if kind == "response.created" {
            if self.response_id.is_some() {
                return Err(event_error(
                    id,
                    format!("{name} emitted duplicate response.created"),
                    frame,
                ));
            }
            let Some(created) = response_id(event).filter(|s| !s.is_empty()) else {
                return Err(event_error(
                    id,
                    format!("{name} response.created is missing response.id"),
                    frame,
                ));
            };
            self.response_id = Some(created.to_string());
            return Ok(ChannelObservation::Frame(frame.into()));
        }
        // Keepalives and provider notifications carry no response state and may precede response.created.
        if !kind.starts_with("response.") {
            return Ok(ChannelObservation::Frame(frame.into()));
        }
        let Some(current) = &self.response_id else {
            return Err(event_error(
                id,
                format!("{name} emitted {kind} before response.created"),
                frame,
            ));
        };
        if let Some(other) = response_id(event).filter(|s| !s.is_empty())
            && other != current
        {
            return Err(event_error(
                id,
                format!("{name} response ID changed during execution"),
                frame,
            ));
        }
        if kind == "response.completed" {
            self.terminal = true;
            return Ok(ChannelObservation::Completed {
                frame: frame.into(),
                checkpoint: None,
            });
        }
        if kind == "response.incomplete" {
            self.terminal = true;
            return Ok(ChannelObservation::Incomplete(frame.into()));
        }
        Ok(ChannelObservation::Frame(frame.into()))
    }
}

impl ChannelDriver for BaseDriver {
    fn create(
        &mut self,
        _checkpoint: Option<&ChannelCheckpoint>,
    ) -> Result<ChannelCreate, AIError> {
        self.response_id = None;
        self.terminal = false;
        Ok(ChannelCreate {
            message: self.message.clone(),
            mode: ChannelMode::Full,
        })
    }

    fn observe(
        &mut self,
        _create: &ChannelCreate,
        frame: &str,
    ) -> Result<ChannelObservation, AIError> {
        let Some(event) = decode_channel_event(frame) else {
            return Err(event_error(
                &self.id,
                format!("Invalid {} WebSocket event", self.name),
                frame,
            ));
        };
        self.observe_event(&event, frame)
    }
}

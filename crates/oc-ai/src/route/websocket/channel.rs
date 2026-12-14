//! Channel transport types: exchange, driver, executor and the frames they exchange.

use crate::error::AIError;
use crate::route::Headers;
use futures::stream::BoxStream;
use serde_json::Value;

/// `ChannelCheckpoint`: protocol-owned continuation state staged by a completed exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelCheckpoint {
    pub protocol: String,
    pub value: Value,
}

/// `ChannelCreate.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    Full,
    Incremental,
}

impl ChannelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Incremental => "incremental",
        }
    }
}

/// `ChannelCreate`: the outbound message of one exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelCreate {
    pub message: String,
    pub mode: ChannelMode,
}

/// `ChannelObservation`: what one inbound frame means for the exchange.
#[derive(Debug, Clone)]
pub enum ChannelObservation {
    Frame(String),
    Completed {
        frame: String,
        checkpoint: Option<ChannelCheckpoint>,
    },
    Incomplete(String),
    ProviderFailure(AIError),
    /// `recovery`: `"retry-full"` or `"rotate-and-retry-full"`.
    Rejected {
        error: AIError,
        recovery: String,
    },
}

impl ChannelObservation {
    /// Every observation except a plain frame ends the exchange.
    pub fn is_terminal(&self) -> bool {
        !matches!(self, Self::Frame(_))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Frame(_) => "frame",
            Self::Completed { .. } => "completed",
            Self::Incomplete(_) => "incomplete",
            Self::ProviderFailure(_) => "provider-failure",
            Self::Rejected { .. } => "rejected",
        }
    }

    /// `observationFrame`: the frame to parse, or the failure.
    pub fn into_frame(self) -> Result<String, AIError> {
        match self {
            Self::Frame(frame) | Self::Completed { frame, .. } | Self::Incomplete(frame) => {
                Ok(frame)
            }
            Self::ProviderFailure(error) | Self::Rejected { error, .. } => Err(error),
        }
    }
}

/// `WebSocketChannelDriver`: builds the outbound message and classifies inbound frames.
pub trait ChannelDriver: Send {
    fn create(&mut self, checkpoint: Option<&ChannelCheckpoint>) -> Result<ChannelCreate, AIError>;
    fn observe(
        &mut self,
        create: &ChannelCreate,
        frame: &str,
    ) -> Result<ChannelObservation, AIError>;
}

/// `WebSocketChannelExchange.connect`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelConnect {
    pub url: String,
    /// Lower-case names.
    pub headers: Headers,
    /// Provider-safe connection age after which the executor reconnects before sending.
    pub rotate_after_ms: Option<u64>,
}

/// Frames of an exchange (text frames, or SSE data of the HTTP fallback).
pub type FrameStream = BoxStream<'static, Result<String, AIError>>;

/// `WebSocketChannelExchange`.
pub struct ChannelExchange {
    pub id: String,
    pub connect: ChannelConnect,
    /// The same request over HTTP (lazy: nothing is sent until the stream is polled).
    pub fallback: Box<dyn FnOnce() -> FrameStream + Send>,
    pub driver: Box<dyn ChannelDriver>,
}

/// `WebSocketChannelExecution`: the frames and the success acknowledgement that commits staged state
/// (called after the decoded route stream ended successfully).
pub struct ChannelExecution {
    pub frames: FrameStream,
    pub complete: Box<dyn FnOnce() + Send>,
}

/// `WebSocketChannelExecutor`.
pub trait ChannelExecutor: Send + Sync {
    fn execute(&self, exchange: ChannelExchange) -> ChannelExecution;
}

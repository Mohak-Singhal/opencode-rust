//! Tool failure types: causes, kinds and the `ToolError` constructor
//! surface (extracted from `tool.rs`; re-exported at `tool::`).

use oc_schema::{Metadata, ToolContent};
use serde::{Deserialize, Serialize};

/// The underlying cause of a tool failure. `toSessionError` unwraps it for the model.
#[derive(Debug, Clone, PartialEq)]
pub enum ErrorCause {
    /// A plain error; `message` may be empty (Effect tagged errors without a message getter).
    Error(String),
    /// A nested tool failure (unwrapped recursively).
    Tool(Box<ToolError>),
    /// `Permission.BlockedError` (message) / `Permission.CorrectedError` (feedback).
    PermissionRejected(String),
}

impl ErrorCause {
    pub fn msg(message: impl Into<String>) -> Self {
        ErrorCause::Error(message.into())
    }
}

/// Classifies how a failure is handled by the session runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolErrorKind {
    /// Ordinary model-visible failure (`ToolFailure`).
    Failure,
    /// User declined a permission request (defect tunnel; ends the step).
    Declined,
    /// User dismissed a question without a message (`The user dismissed this question`; ends the step).
    QuestionDismissed,
    /// Location shut down while waiting for an interaction.
    LocationClosed,
    /// Cancelled via the context's cancellation token.
    Interrupted,
}

/// A tool failure (`Tool.Error` / `ToolFailure`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolError {
    pub message: String,
    pub cause: Option<ErrorCause>,
    pub content: Option<Vec<ToolContent>>,
    pub metadata: Option<Box<Metadata>>,
    pub kind: ToolErrorKind,
}

/// `SessionError.Error` subset produced by `toSessionError` for tool failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionErrorInfo {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
}

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
            content: None,
            metadata: None,
            kind: ToolErrorKind::Failure,
        }
    }

    pub fn with_cause(message: impl Into<String>, cause: ErrorCause) -> Self {
        Self {
            cause: Some(cause),
            ..Self::new(message)
        }
    }

    pub fn caused_by(message: impl Into<String>, cause: impl Into<String>) -> Self {
        Self::with_cause(message, ErrorCause::Error(cause.into()))
    }

    pub fn declined() -> Self {
        Self {
            kind: ToolErrorKind::Declined,
            ..Self::new("The user declined this tool call")
        }
    }

    pub fn question_dismissed() -> Self {
        Self {
            kind: ToolErrorKind::QuestionDismissed,
            ..Self::new("The user dismissed this question")
        }
    }

    pub fn location_closed() -> Self {
        Self {
            kind: ToolErrorKind::LocationClosed,
            ..Self::new("Interaction cancelled because the location shut down")
        }
    }

    pub fn interrupted() -> Self {
        Self {
            kind: ToolErrorKind::Interrupted,
            ..Self::new("Tool execution interrupted")
        }
    }

    pub fn with_metadata(mut self, metadata: Metadata) -> Self {
        self.metadata = Some(Box::new(metadata));
        self
    }

    /// True for failures that tunnel past leaf error mapping (declines, dismissals, interrupts).
    pub fn is_defect(&self) -> bool {
        self.kind != ToolErrorKind::Failure
    }

    /// Wrap a lower-level error as the cause of a leaf failure, unless it is a defect
    /// (declines/interrupts pass through untouched, like upstream `mapError` blankets).
    pub fn wrap(self, message: impl Into<String>) -> Self {
        if self.is_defect() {
            return self;
        }
        ToolError::with_cause(message, ErrorCause::Tool(Box::new(self)))
    }

    /// `toSessionError` for a tool failure (§0.9): unwrap the cause recursively; an empty
    /// cause message falls back to this failure's message.
    pub fn to_session_error(&self) -> SessionErrorInfo {
        let Some(cause) = &self.cause else {
            return SessionErrorInfo {
                kind: "tool.execution".into(),
                message: self.message.clone(),
            };
        };
        let unwrapped = match cause {
            ErrorCause::Error(message) => SessionErrorInfo {
                kind: "unknown".into(),
                message: message.clone(),
            },
            ErrorCause::PermissionRejected(message) => SessionErrorInfo {
                kind: "permission.rejected".into(),
                message: message.clone(),
            },
            ErrorCause::Tool(inner) => inner.to_session_error(),
        };
        if unwrapped.message.is_empty() {
            SessionErrorInfo {
                kind: "tool.execution".into(),
                message: self.message.clone(),
            }
        } else {
            unwrapped
        }
    }

    /// The text the model sees.
    pub fn model_message(&self) -> String {
        self.to_session_error().message
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ToolError {}

//! `SessionEvent` accessors (extracted from `event.rs`).

use serde_json::Value;

use super::SessionEvent;

impl SessionEvent {
    pub fn session_id(&self) -> &str {
        session_id_of(self)
    }

    pub fn type_name(&self) -> String {
        let v = serde_json::to_value(self).expect("events are plain serializable data");
        v["type"].as_str().unwrap_or_default().to_string()
    }

    /// Schema version of the event definition.
    pub fn version(&self) -> u32 {
        match self {
            SessionEvent::Deleted { .. }
            | SessionEvent::Forked { .. }
            | SessionEvent::InstructionsUpdated { .. }
            | SessionEvent::ToolSuccess { .. }
            | SessionEvent::ToolFailed { .. } => 2,
            _ => 1,
        }
    }

    /// Payload without the `type` tag.
    pub fn data(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("events are plain serializable data");
        if let Value::Object(m) = &mut v {
            m.shift_remove("type");
        }
        v
    }

    /// Decode a payload by event type. Stored events decode through here, so payloads written in older
    /// shapes are upgraded in one place (`bus.ts` `decodeStoredData`).
    pub fn from_parts(kind: &str, data: Value) -> serde_json::Result<SessionEvent> {
        let mut v = crate::legacy::event(kind, data);
        if let Value::Object(m) = &mut v {
            m.insert("type".into(), Value::String(kind.into()));
        }
        serde_json::from_value(v)
    }
}

fn session_id_of(e: &SessionEvent) -> &str {
    use SessionEvent::*;
    match e {
        Created { session_id, .. }
        | AgentSelected { session_id, .. }
        | ModelSelected { session_id, .. }
        | Moved { session_id, .. }
        | Renamed { session_id, .. }
        | MetadataUpdated { session_id, .. }
        | Permissions { session_id, .. }
        | Viewed { session_id, .. }
        | Archived { session_id }
        | Unarchived { session_id }
        | MessageContentUpdated { session_id, .. }
        | UsageRecorded { session_id, .. }
        | Deleted { session_id }
        | Forked { session_id, .. }
        | InboxDelivered { session_id, .. }
        | InboxEnqueued { session_id, .. }
        | InboxCancelled { session_id, .. }
        | InboxDeliveryChanged { session_id, .. }
        | ExecutionStarted { session_id }
        | ExecutionSucceeded { session_id }
        | ExecutionFailed { session_id, .. }
        | ExecutionInterrupted { session_id, .. }
        | InstructionsUpdated { session_id, .. }
        | Synthetic { session_id, .. }
        | SkillActivated { session_id, .. }
        | ShellStarted { session_id, .. }
        | ShellEnded { session_id, .. }
        | StepStarted { session_id, .. }
        | StepFirstToken { session_id, .. }
        | StepStreamed { session_id, .. }
        | StepEnded { session_id, .. }
        | StepFailed { session_id, .. }
        | TextStarted { session_id, .. }
        | TextEnded { session_id, .. }
        | ReasoningStarted { session_id, .. }
        | ReasoningEnded { session_id, .. }
        | ToolInputStarted { session_id, .. }
        | ToolInputEnded { session_id, .. }
        | ToolCalled { session_id, .. }
        | ToolSuccess { session_id, .. }
        | ToolFailed { session_id, .. }
        | RetryScheduled { session_id, .. }
        | CompactionStarted { session_id, .. }
        | CompactionEnded { session_id, .. }
        | CompactionFailed { session_id, .. }
        | RevertStaged { session_id, .. }
        | RevertCleared { session_id }
        | RevertCommitted { session_id, .. } => session_id,
    }
}
